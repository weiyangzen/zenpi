//! Thin 1-to-many subagent supervision state layered on [`HeadlessAgentBridge`].
//!
//! Tracks live child subagents spawned by the current host without duplicating
//! the bridge's preview/attention/approval wire state: each thread wraps the
//! canonical [`AgentPreviewSnapshot`] alongside the full pending
//! [`ApprovalRequest`] (so interactive hosts can render full diff previews),
//! monotonic spawn order, unread event badge count, token usage, and per-worker
//! comm ring residency.
#![forbid(unsafe_code)]

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    approval::ApprovalRequest,
    backend::Usage,
    synergy::{
        agent_graph::AgentStatus,
        bridge::{
            AgentBridge, AgentPreviewSnapshot, BridgeLifecyclePhase, BridgeTransport,
            HeadlessAgentBridge, PendingBridgeApproval,
        },
    },
};

/// Compact single-worker projection combining the v1 bridge preview with the
/// full pending [`ApprovalRequest`] and supervisor accounting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubagentThreadSnapshot {
    pub preview: AgentPreviewSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_request: Option<ApprovalRequest>,
    pub spawn_order: u64,
    pub unread_events: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_usage: Option<Usage>,
    pub comm_ring_bytes: usize,
}

/// Thin live subagent tracker wrapping [`HeadlessAgentBridge`].
pub struct SubagentSupervisor {
    bridge: HeadlessAgentBridge,
    pending_requests: HashMap<String, ApprovalRequest>,
    spawn_orders: HashMap<String, u64>,
    unread_events: HashMap<String, usize>,
    last_usage: HashMap<String, Usage>,
    comm_ring_bytes: HashMap<String, usize>,
    next_spawn_order: u64,
}

impl Default for SubagentSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl SubagentSupervisor {
    pub fn new() -> Self {
        Self {
            bridge: HeadlessAgentBridge::new(),
            pending_requests: HashMap::new(),
            spawn_orders: HashMap::new(),
            unread_events: HashMap::new(),
            last_usage: HashMap::new(),
            comm_ring_bytes: HashMap::new(),
            next_spawn_order: 1,
        }
    }

    pub fn with_transport(transport: Box<dyn BridgeTransport>) -> Self {
        Self {
            bridge: HeadlessAgentBridge::with_transport(transport),
            pending_requests: HashMap::new(),
            spawn_orders: HashMap::new(),
            unread_events: HashMap::new(),
            last_usage: HashMap::new(),
            comm_ring_bytes: HashMap::new(),
            next_spawn_order: 1,
        }
    }

    pub fn bridge(&self) -> &HeadlessAgentBridge {
        &self.bridge
    }

    pub fn bridge_mut(&mut self) -> &mut HeadlessAgentBridge {
        &mut self.bridge
    }

    pub fn register_worker(
        &mut self,
        agent_id: impl Into<String>,
        session_ref: Option<String>,
        now_ms: u64,
    ) -> u64 {
        let agent_id = agent_id.into();
        self.bridge
            .register_agent(agent_id.clone(), AgentStatus::Running, session_ref, now_ms);
        let _ = self.bridge.attach(&agent_id);
        let order = *self
            .spawn_orders
            .entry(agent_id.clone())
            .or_insert_with(|| {
                let assigned = self.next_spawn_order;
                self.next_spawn_order = self.next_spawn_order.saturating_add(1);
                assigned
            });
        self.unread_events.entry(agent_id.clone()).or_insert(0);
        self.comm_ring_bytes.entry(agent_id).or_insert(0);
        order
    }

    pub fn unregister_worker(&mut self, agent_id: &str) {
        let _ = self.bridge.detach(agent_id);
        self.pending_requests.remove(agent_id);
        self.spawn_orders.remove(agent_id);
        self.unread_events.remove(agent_id);
        self.last_usage.remove(agent_id);
        self.comm_ring_bytes.remove(agent_id);
    }

    pub fn set_comm_ring_bytes(&mut self, agent_id: &str, bytes: usize) {
        if self.spawn_orders.contains_key(agent_id) {
            self.comm_ring_bytes.insert(agent_id.to_owned(), bytes);
        }
    }

    /// Parse one real headless v2 stdout JSONL frame (envelope or direct event)
    /// and fold it into the wrapped [`HeadlessAgentBridge`] + full approval map.
    pub fn apply_v2_frame(&mut self, agent_id: &str, frame: &Value, now_ms: u64) {
        if !self.spawn_orders.contains_key(agent_id) {
            self.register_worker(agent_id, None, now_ms);
        }
        let seq = frame.get("sequence").and_then(Value::as_u64).unwrap_or(0);
        let turn_id = frame
            .get("turn_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let outer_type = frame.get("type").and_then(Value::as_str).unwrap_or("");
        if outer_type == "response" {
            self.apply_response_frame(agent_id, frame, seq, turn_id, now_ms);
            return;
        }
        let inner = if outer_type == "event" {
            frame.get("event").unwrap_or(frame)
        } else {
            frame
        };
        let kind = inner.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "text_delta" => {
                if let Some(delta) = inner
                    .get("delta")
                    .or_else(|| inner.get("text"))
                    .and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    let line = compact_preview(delta);
                    let _ = self
                        .bridge
                        .record_stream_event(agent_id, seq, line, turn_id, now_ms);
                    self.bridge
                        .register_agent(agent_id, AgentStatus::Running, None, now_ms);
                    self.bump_unread(agent_id);
                }
            }
            "reasoning_delta" => {
                if let Some(delta) = inner
                    .get("delta")
                    .or_else(|| inner.get("text"))
                    .and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    let line = format!("[thinking] {}", compact_preview(delta));
                    let _ = self
                        .bridge
                        .record_stream_event(agent_id, seq, line, turn_id, now_ms);
                    self.bridge
                        .register_agent(agent_id, AgentStatus::Running, None, now_ms);
                }
            }
            "tool_call" => {
                let tool = inner
                    .get("name")
                    .or_else(|| inner.get("tool"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let _ = self.bridge.record_stream_event(
                    agent_id,
                    seq,
                    format!("▸ {tool}"),
                    turn_id,
                    now_ms,
                );
                self.bridge
                    .register_agent(agent_id, AgentStatus::Running, None, now_ms);
                self.bump_unread(agent_id);
            }
            "tool_result" => {
                let tool = inner
                    .get("tool")
                    .or_else(|| inner.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let ok = inner
                    .get("status")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s == "success");
                let glyph = if ok { "✓" } else { "✗" };
                let _ = self.bridge.record_stream_event(
                    agent_id,
                    seq,
                    format!("{glyph} {tool}"),
                    turn_id,
                    now_ms,
                );
                self.bump_unread(agent_id);
            }
            "approval_request" => {
                let payload = inner.get("approval").unwrap_or(inner);
                if let Ok(req) = serde_json::from_value::<ApprovalRequest>(payload.clone()) {
                    let digest = req.digest().unwrap_or_default();
                    let summary = approval_summary(&req);
                    let pending = PendingBridgeApproval {
                        request_id: req.request_id.clone(),
                        digest,
                        tool: req.tool.clone(),
                        summary: summary.clone(),
                        stale_preview: false,
                    };
                    self.pending_requests.insert(agent_id.to_owned(), req);
                    let _ = self.bridge.set_pending_approval(agent_id, pending);
                    let _ = self.bridge.record_stream_event(
                        agent_id,
                        seq,
                        format!("! approval: {summary}"),
                        turn_id,
                        now_ms,
                    );
                    self.bump_unread(agent_id);
                }
            }
            "usage" => {
                let payload = inner.get("usage").unwrap_or(inner);
                if let Ok(usage) = serde_json::from_value::<Usage>(payload.clone()) {
                    self.last_usage.insert(agent_id.to_owned(), usage);
                }
            }
            "completed" | "turn_completed" => {
                if let Some(usage_val) = inner.get("usage")
                    && let Ok(usage) = serde_json::from_value::<Usage>(usage_val.clone())
                {
                    self.last_usage.insert(agent_id.to_owned(), usage);
                }
                self.pending_requests.remove(agent_id);
                self.bridge
                    .register_agent(agent_id, AgentStatus::Green, None, now_ms);
                let _ =
                    self.bridge
                        .record_stream_event(agent_id, seq, "completed", turn_id, now_ms);
                self.bump_unread(agent_id);
            }
            "error" | "failed" => {
                let msg = inner
                    .get("message")
                    .or_else(|| inner.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("worker error");
                self.pending_requests.remove(agent_id);
                self.bridge
                    .register_agent(agent_id, AgentStatus::Red, None, now_ms);
                let _ = self.bridge.record_stream_event(
                    agent_id,
                    seq,
                    format!("✗ {}", compact_preview(msg)),
                    turn_id,
                    now_ms,
                );
                self.bump_unread(agent_id);
            }
            _ => {}
        }
    }

    fn apply_response_frame(
        &mut self,
        agent_id: &str,
        frame: &Value,
        seq: u64,
        turn_id: Option<String>,
        now_ms: u64,
    ) {
        let success = frame
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let command = frame
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("response");
        if let Some(usage_val) = frame.get("data").and_then(|d| d.get("usage"))
            && let Ok(usage) = serde_json::from_value::<Usage>(usage_val.clone())
        {
            self.last_usage.insert(agent_id.to_owned(), usage);
        }
        if !success {
            let err = frame
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("command failed");
            self.bridge
                .register_agent(agent_id, AgentStatus::Red, None, now_ms);
            let _ = self.bridge.record_stream_event(
                agent_id,
                seq,
                format!("✗ {command}: {}", compact_preview(err)),
                turn_id,
                now_ms,
            );
            self.bump_unread(agent_id);
            return;
        }
        match command {
            "prompt" | "steer" => {
                self.pending_requests.remove(agent_id);
                self.bridge
                    .register_agent(agent_id, AgentStatus::Green, None, now_ms);
                self.bump_unread(agent_id);
            }
            "approve" | "approval" => {
                self.pending_requests.remove(agent_id);
                self.bridge
                    .register_agent(agent_id, AgentStatus::Running, None, now_ms);
            }
            "cancel" => {
                self.pending_requests.remove(agent_id);
                self.bridge
                    .register_agent(agent_id, AgentStatus::Idle, None, now_ms);
            }
            "shutdown" => {
                self.pending_requests.remove(agent_id);
                let _ = self
                    .bridge
                    .set_phase(agent_id, BridgeLifecyclePhase::Disconnected);
            }
            _ => {}
        }
    }

    pub fn clear_pending_approval(
        &mut self,
        agent_id: &str,
        request_id: &str,
        next_status: AgentStatus,
        now_ms: u64,
    ) {
        if self
            .pending_requests
            .get(agent_id)
            .is_some_and(|req| req.request_id == request_id)
        {
            self.pending_requests.remove(agent_id);
        }
        self.bridge
            .register_agent(agent_id, next_status, None, now_ms);
    }

    pub fn mark_seen(&mut self, agent_id: &str) {
        self.unread_events.insert(agent_id.to_owned(), 0);
        let _ = self.bridge.mark_seen(agent_id);
    }

    pub fn snapshot(&self, agent_id: &str) -> Option<SubagentThreadSnapshot> {
        let preview = self.bridge.peek(agent_id).ok()?;
        Some(SubagentThreadSnapshot {
            preview,
            pending_request: self.pending_requests.get(agent_id).cloned(),
            spawn_order: self.spawn_orders.get(agent_id).copied().unwrap_or(0),
            unread_events: self.unread_events.get(agent_id).copied().unwrap_or(0),
            last_usage: self.last_usage.get(agent_id).cloned(),
            comm_ring_bytes: self.comm_ring_bytes.get(agent_id).copied().unwrap_or(0),
        })
    }

    pub fn snapshots_ordered(&self) -> Vec<SubagentThreadSnapshot> {
        let mut out: Vec<SubagentThreadSnapshot> = self
            .spawn_orders
            .keys()
            .filter_map(|id| self.snapshot(id))
            .collect();
        out.sort_by_key(|snap| (snap.spawn_order, snap.preview.agent_id.clone()));
        out
    }

    pub fn pending_approval_count(&self) -> usize {
        self.pending_requests.len()
    }

    pub fn pending_request(&self, agent_id: &str) -> Option<&ApprovalRequest> {
        self.pending_requests.get(agent_id)
    }

    fn bump_unread(&mut self, agent_id: &str) {
        let entry = self.unread_events.entry(agent_id.to_owned()).or_insert(0);
        *entry = entry.saturating_add(1);
    }
}

fn compact_preview(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|ch| {
            if ch == '\n' || ch == '\r' || ch == '\t' {
                ' '
            } else {
                ch
            }
        })
        .take(160)
        .collect();
    cleaned.trim().to_owned()
}

fn approval_summary(req: &ApprovalRequest) -> String {
    if let Some(path) = req.arguments.get("path").and_then(Value::as_str) {
        return format!("{} {path}", req.tool);
    }
    if let Some(cmd) = req.arguments.get("command").and_then(Value::as_str) {
        return format!("{} {}", req.tool, compact_preview(cmd));
    }
    req.tool.clone()
}
