//! Concise 1-6 line plain-text human card formatters for slash command views.
//!
//! Headless JSONL mode continues returning structured JSON envelopes while
//! `--solo` and `--mode tui` render clean, human-readable cards through these
//! typed summaries and formatters — never dumping raw JSON objects into chat.

use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_CARD_LINES: usize = 6;
const MAX_LINE_CHARS: usize = 120;

/// Typed summary for `/status` cards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusCard {
    pub session_id: String,
    pub model: String,
    pub backend: String,
    pub approval_mode: String,
    pub turns: Option<u64>,
    pub workspace: Option<String>,
}

impl StatusCard {
    pub fn from_value(value: &Value) -> Self {
        Self {
            session_id: pick_str(value, &["session_id", "id"]).unwrap_or_else(|| "none".into()),
            model: pick_str(value, &["model", "active_model"]).unwrap_or_else(|| "default".into()),
            backend: pick_str(value, &["backend", "provider"]).unwrap_or_else(|| "unknown".into()),
            approval_mode: pick_str(value, &["approval_mode", "approval", "mode"])
                .unwrap_or_else(|| "ask".into()),
            turns: pick_u64(value, &["turns", "turn_count", "history_len"]),
            workspace: pick_str(value, &["workspace", "cwd", "project_cwd"]),
        }
    }

    pub fn render(&self) -> String {
        let mut lines = vec![format!(
            "status  model: {} ({})  approval: {}",
            clean_inline(&self.model, 40),
            clean_inline(&self.backend, 24),
            clean_inline(&self.approval_mode, 16),
        )];
        let mut meta = format!("session: {}", clean_inline(&self.session_id, 48));
        if let Some(turns) = self.turns {
            meta.push_str(&format!("  turns: {turns}"));
        }
        lines.push(meta);
        if let Some(workspace) = &self.workspace {
            lines.push(format!("workspace: {}", clean_inline(workspace, 96)));
        }
        clamp_card(lines)
    }
}

/// Typed summary for `/model` cards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCard {
    pub model: String,
    pub provider: Option<String>,
    pub reasoning: Option<String>,
}

impl ModelCard {
    pub fn from_value(value: &Value) -> Self {
        let selection = value.get("selection").unwrap_or(value);
        Self {
            model: pick_str(selection, &["model", "id", "name"])
                .or_else(|| pick_str(value, &["model", "name"]))
                .unwrap_or_else(|| "default".into()),
            provider: pick_str(selection, &["provider", "backend"])
                .or_else(|| pick_str(value, &["provider", "backend"])),
            reasoning: pick_str(selection, &["reasoning_effort", "reasoning"])
                .or_else(|| pick_str(value, &["reasoning_effort", "reasoning"])),
        }
    }

    pub fn render(&self) -> String {
        let mut line = format!("model: {}", clean_inline(&self.model, 64));
        if let Some(provider) = &self.provider {
            line.push_str(&format!(" ({})", clean_inline(provider, 32)));
        }
        if let Some(reasoning) = &self.reasoning {
            line.push_str(&format!("  reasoning: {}", clean_inline(reasoning, 20)));
        }
        clamp_card(vec![line])
    }
}

/// Typed summary for `/tools` cards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolsCard {
    pub names: Vec<String>,
}

impl ToolsCard {
    pub fn from_value(value: &Value) -> Self {
        let mut names = Vec::new();
        if let Some(items) = value
            .get("tools")
            .or_else(|| value.get("entries"))
            .and_then(Value::as_array)
        {
            for item in items {
                if let Some(name) = item
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| pick_str(item, &["name", "id"]))
                {
                    names.push(clean_inline(&name, 36));
                }
            }
        }
        Self { names }
    }

    pub fn render(&self) -> String {
        if self.names.is_empty() {
            return "tools: none enabled".into();
        }
        let shown = self.names.len().min(12);
        let mut summary = self.names[..shown].join(", ");
        if self.names.len() > shown {
            summary.push_str(&format!(" (+{} more)", self.names.len() - shown));
        }
        clamp_card(vec![format!(
            "tools ({}): {}",
            self.names.len(),
            clean_inline(&summary, 100)
        )])
    }
}

/// Typed summary for `/trajectory` cards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrajectoryCard {
    pub turns: u64,
    pub tool_calls: u64,
    pub branches: u64,
    pub active_leaf: Option<String>,
}

impl TrajectoryCard {
    pub fn from_value(value: &Value) -> Self {
        Self {
            turns: pick_u64(value, &["turn_count", "turns", "total_turns"]).unwrap_or(0),
            tool_calls: pick_u64(value, &["tool_calls", "tool_count"]).unwrap_or(0),
            branches: pick_u64(value, &["branches", "branch_count"]).unwrap_or(1),
            active_leaf: pick_str(value, &["active_leaf", "leaf", "head"]),
        }
    }

    pub fn render(&self) -> String {
        let mut lines = vec![format!(
            "trajectory  turns: {}  tools: {}  branches: {}",
            self.turns, self.tool_calls, self.branches
        )];
        if let Some(leaf) = &self.active_leaf {
            lines.push(format!("leaf: {}", clean_inline(leaf, 64)));
        }
        clamp_card(lines)
    }
}

/// Typed summary for `/budget` cards.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BudgetCard {
    pub used_tokens: Option<u64>,
    pub max_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub max_cost_usd: Option<f64>,
    pub remaining_wall_ms: Option<u64>,
}

impl BudgetCard {
    pub fn from_value(value: &Value) -> Self {
        Self {
            used_tokens: pick_u64(value, &["used_tokens", "tokens_used", "total_tokens"]),
            max_tokens: pick_u64(value, &["max_tokens", "token_limit", "context_window"]),
            cost_usd: pick_f64(value, &["cost_usd", "spent_usd", "total_cost_usd"]),
            max_cost_usd: pick_f64(value, &["max_cost_usd", "cost_limit_usd"]),
            remaining_wall_ms: pick_u64(value, &["remaining_wall_ms", "wall_ms"]),
        }
    }

    pub fn render(&self) -> String {
        let mut parts = Vec::new();
        match (self.used_tokens, self.max_tokens) {
            (Some(used), Some(max)) if max > 0 => {
                let pct = (used.saturating_mul(100)) / max;
                parts.push(format!("tokens: {used}/{max} ({pct}%)"));
            }
            (Some(used), _) => parts.push(format!("tokens: {used}")),
            (None, Some(max)) => parts.push(format!("token limit: {max}")),
            (None, None) => {}
        }
        match (self.cost_usd, self.max_cost_usd) {
            (Some(cost), Some(max)) => parts.push(format!("cost: ${cost:.4}/${max:.2}")),
            (Some(cost), None) => parts.push(format!("cost: ${cost:.4}")),
            (None, Some(max)) => parts.push(format!("cost limit: ${max:.2}")),
            (None, None) => {}
        }
        if let Some(ms) = self.remaining_wall_ms {
            parts.push(format!("wall: {}s", ms / 1000));
        }
        if parts.is_empty() {
            "budget: unlimited".into()
        } else {
            clamp_card(vec![format!("budget  {}", parts.join("  "))])
        }
    }
}

/// Typed summary for `/cost` cards.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CostCard {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cost_usd: f64,
    pub model: Option<String>,
}

impl CostCard {
    pub fn from_value(value: &Value) -> Self {
        Self {
            input_tokens: pick_u64(value, &["input_tokens", "prompt_tokens"]).unwrap_or(0),
            output_tokens: pick_u64(value, &["output_tokens", "completion_tokens"]).unwrap_or(0),
            cached_tokens: pick_u64(value, &["cached_tokens", "cached_input_tokens"]).unwrap_or(0),
            cost_usd: pick_f64(value, &["cost_usd", "total_cost_usd", "estimated_cost_usd"])
                .unwrap_or(0.0),
            model: pick_str(value, &["model"]),
        }
    }

    pub fn render(&self) -> String {
        let mut header = format!("cost  ${:.4}", self.cost_usd);
        if let Some(model) = &self.model {
            header.push_str(&format!("  model: {}", clean_inline(model, 40)));
        }
        let usage = format!(
            "tokens  in: {}  out: {}  cached: {}",
            self.input_tokens, self.output_tokens, self.cached_tokens
        );
        clamp_card(vec![header, usage])
    }
}

/// Render a concise 1-6 line `/status` card.
pub fn format_status_card(value: &Value) -> String {
    StatusCard::from_value(value).render()
}

/// Render a concise 1-6 line `/model` card.
pub fn format_model_card(value: &Value) -> String {
    ModelCard::from_value(value).render()
}

/// Render a concise 1-6 line `/models` card.
pub fn format_models_card(value: &Value) -> String {
    let mut lines = Vec::new();
    if let Some(sel) = value.get("selection") {
        let active = pick_str(sel, &["model", "id"]).unwrap_or_else(|| "default".into());
        let provider = pick_str(sel, &["provider", "backend"]).unwrap_or_default();
        if provider.is_empty() {
            lines.push(format!("models  active: {}", clean_inline(&active, 48)));
        } else {
            lines.push(format!(
                "models  active: {} ({})",
                clean_inline(&active, 44),
                clean_inline(&provider, 24)
            ));
        }
    }
    let items = value
        .get("models")
        .or_else(|| value.get("entries"))
        .and_then(Value::as_array);
    match items {
        Some(list) if !list.is_empty() => {
            if lines.is_empty() {
                lines.push(format!("models ({})", list.len()));
            }
            let cap = MAX_CARD_LINES.saturating_sub(lines.len() + 1).max(1);
            for item in list.iter().take(cap) {
                let id = item
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| pick_str(item, &["id", "model", "name", "profile"]))
                    .unwrap_or_else(|| "unnamed".into());
                let provider = pick_str(item, &["provider", "backend"]);
                let entry = match provider {
                    Some(p) => format!("  {} ({})", clean_inline(&id, 48), clean_inline(&p, 24)),
                    None => format!("  {}", clean_inline(&id, 64)),
                };
                lines.push(entry);
            }
            if list.len() > cap {
                lines.push(format!("  ... (+{} more)", list.len() - cap));
            }
        }
        _ => {
            if lines.is_empty() {
                lines.push("models: none configured".into());
            }
        }
    }
    clamp_card(lines)
}

/// Render a concise 1-6 line `/tools` card.
pub fn format_tools_card(value: &Value) -> String {
    ToolsCard::from_value(value).render()
}

/// Render a concise 1-6 line `/sessions` card.
pub fn format_sessions_card(value: &Value) -> String {
    let list = value
        .get("sessions")
        .or_else(|| value.get("entries"))
        .or_else(|| value.get("items"))
        .and_then(Value::as_array);
    let Some(list) = list else {
        if let Some(id) = pick_str(value, &["session_id", "new_session_id", "id"]) {
            let action =
                pick_str(value, &["action", "command"]).unwrap_or_else(|| "session".into());
            return clamp_card(vec![format!(
                "{}: {}",
                clean_inline(&action, 20),
                clean_inline(&id, 64)
            )]);
        }
        return format_generic_card("sessions", value);
    };
    if list.is_empty() {
        return "sessions: none found".into();
    }
    let mut lines = vec![format!("sessions ({})", list.len())];
    let cap = MAX_CARD_LINES.saturating_sub(2);
    for entry in list.iter().take(cap) {
        let id = pick_str(entry, &["session_id", "id", "path"]).unwrap_or_else(|| "?".into());
        let title = pick_str(entry, &["title", "name", "summary"]);
        let turns = pick_u64(entry, &["turns", "turn_count"]);
        let mut row = format!("  {}", clean_inline(&id, 36));
        if let Some(t) = turns {
            row.push_str(&format!(" ({t}t)"));
        }
        if let Some(title) = title {
            row.push_str(&format!("  {}", clean_inline(&title, 44)));
        }
        lines.push(row);
    }
    if list.len() > cap {
        lines.push(format!("  ... (+{} more)", list.len() - cap));
    }
    clamp_card(lines)
}

/// Render a concise 1-6 line `/trajectory` card.
pub fn format_trajectory_card(value: &Value) -> String {
    TrajectoryCard::from_value(value).render()
}

/// Render a concise 1-6 line `/budget` card.
pub fn format_budget_card(value: &Value) -> String {
    BudgetCard::from_value(value).render()
}

/// Render a concise 1-6 line `/tasks` card.
pub fn format_tasks_card(value: &Value) -> String {
    let list = value
        .get("tasks")
        .or_else(|| value.get("entries"))
        .and_then(Value::as_array);
    let Some(list) = list else {
        return format_generic_card("tasks", value);
    };
    if list.is_empty() {
        return "tasks: none active".into();
    }
    let mut lines = vec![format!("tasks ({})", list.len())];
    let cap = MAX_CARD_LINES.saturating_sub(2);
    for item in list.iter().take(cap) {
        let id = pick_str(item, &["id", "request_id", "task_id"]).unwrap_or_else(|| "task".into());
        let state = pick_str(item, &["state", "status"]).unwrap_or_else(|| "unknown".into());
        let summary = pick_str(item, &["summary", "title", "command"]);
        let mut row = format!("  {} [{}]", clean_inline(&id, 28), clean_inline(&state, 16));
        if let Some(s) = summary {
            row.push_str(&format!("  {}", clean_inline(&s, 48)));
        }
        lines.push(row);
    }
    if list.len() > cap {
        lines.push(format!("  ... (+{} more)", list.len() - cap));
    }
    clamp_card(lines)
}

/// Render a concise 1-6 line `/auth` card.
pub fn format_auth_card(value: &Value) -> String {
    let provider = pick_str(value, &["provider", "backend"]).unwrap_or_else(|| "default".into());
    let mode = pick_str(value, &["mode", "method", "kind"]).unwrap_or_else(|| "unknown".into());
    let status = match value.get("authenticated").and_then(Value::as_bool) {
        Some(true) => "signed in",
        Some(false) => "signed out",
        None => value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("configured"),
    };
    let mut lines = vec![format!(
        "auth  provider: {}  status: {} ({})",
        clean_inline(&provider, 28),
        clean_inline(status, 20),
        clean_inline(&mode, 20)
    )];
    if let Some(account) = pick_str(value, &["account", "identity", "email", "credential_ref"]) {
        lines.push(format!("account: {}", clean_inline(&account, 72)));
    }
    clamp_card(lines)
}

/// Render a concise 1-6 line `/help` card.
pub fn format_help_card(value: &Value) -> String {
    if let Some(text) = value.get("text").and_then(Value::as_str) {
        let raw_lines: Vec<String> = text
            .lines()
            .map(|line| clean_inline(line, MAX_LINE_CHARS))
            .filter(|line| !line.is_empty())
            .collect();
        if raw_lines.is_empty() {
            return "help: type /help <command> for details".into();
        }
        if raw_lines.len() <= MAX_CARD_LINES {
            return raw_lines.join("\n");
        }
        let mut out = raw_lines[..MAX_CARD_LINES - 1].to_vec();
        out.push(format!(
            "... (+{} more lines; use /help <command>)",
            raw_lines.len() - (MAX_CARD_LINES - 1)
        ));
        return out.join("\n");
    }
    format_generic_card("help", value)
}

/// Render a concise 1-6 line `/cost` card.
pub fn format_cost_card(value: &Value) -> String {
    CostCard::from_value(value).render()
}

/// Render a concise 1-6 line `/agent` card.
pub fn format_agent_card(value: &Value) -> String {
    let list = value
        .get("agents")
        .or_else(|| value.get("children"))
        .or_else(|| value.get("workers"))
        .and_then(Value::as_array);
    let Some(list) = list else {
        return format_generic_card("agent", value);
    };
    if list.is_empty() {
        return "agents: none running".into();
    }
    let mut lines = vec![format!("agents ({})", list.len())];
    let cap = MAX_CARD_LINES.saturating_sub(2);
    for item in list.iter().take(cap) {
        let id =
            pick_str(item, &["id", "agent_id", "session_id"]).unwrap_or_else(|| "agent".into());
        let state = pick_str(item, &["state", "status"]).unwrap_or_else(|| "idle".into());
        let model = pick_str(item, &["model"]);
        let mut row = format!("  {} [{}]", clean_inline(&id, 30), clean_inline(&state, 16));
        if let Some(m) = model {
            row.push_str(&format!("  {}", clean_inline(&m, 36)));
        }
        lines.push(row);
    }
    if list.len() > cap {
        lines.push(format!("  ... (+{} more)", list.len() - cap));
    }
    clamp_card(lines)
}

/// Render a concise 1-6 line `/mail` (or `/mailbox`) card.
pub fn format_mail_card(value: &Value) -> String {
    let list = value
        .get("messages")
        .or_else(|| value.get("items"))
        .and_then(Value::as_array);
    let Some(list) = list else {
        if let Some(id) = pick_str(value, &["message_id", "id"]) {
            let status =
                pick_str(value, &["status", "action", "outcome"]).unwrap_or_else(|| "ok".into());
            return clamp_card(vec![format!(
                "mail  {} [{}]",
                clean_inline(&id, 44),
                clean_inline(&status, 20)
            )]);
        }
        return format_generic_card("mail", value);
    };
    if list.is_empty() {
        return "mail: inbox empty".into();
    }
    let mut lines = vec![format!("mail ({} messages)", list.len())];
    let cap = MAX_CARD_LINES.saturating_sub(2);
    for item in list.iter().take(cap) {
        let envelope = item.get("message").unwrap_or(item);
        let id = pick_str(envelope, &["id", "message_id"]).unwrap_or_else(|| "msg".into());
        let from = pick_str(envelope, &["from", "sender", "source_session_id"])
            .unwrap_or_else(|| "peer".into());
        let kind = pick_str(envelope, &["kind", "status", "type"]).unwrap_or_else(|| "note".into());
        lines.push(format!(
            "  {}  from: {} [{}]",
            clean_inline(&id, 24),
            clean_inline(&from, 28),
            clean_inline(&kind, 18)
        ));
    }
    if list.len() > cap {
        lines.push(format!("  ... (+{} more)", list.len() - cap));
    }
    clamp_card(lines)
}

/// Format any slash command view value as a concise 1-6 line plain-text human card.
pub fn format_view_card(command: &str, value: &Value) -> String {
    let normalized = command.trim().trim_start_matches('/').to_ascii_lowercase();
    match normalized.as_str() {
        "status" => format_status_card(value),
        "model" => format_model_card(value),
        "models" => format_models_card(value),
        "tools" => format_tools_card(value),
        "sessions" | "session" => format_sessions_card(value),
        "trajectory" => format_trajectory_card(value),
        "budget" => format_budget_card(value),
        "tasks" | "task" => format_tasks_card(value),
        "auth" => format_auth_card(value),
        "help" | "?" => format_help_card(value),
        "cost" => format_cost_card(value),
        "agent" | "agents" => format_agent_card(value),
        "mail" | "mailbox" => format_mail_card(value),
        other => format_generic_card(other, value),
    }
}

fn format_generic_card(command: &str, value: &Value) -> String {
    let label = if command.is_empty() { "view" } else { command };
    match value {
        Value::Null => format!("{label}: ok"),
        Value::Bool(b) => format!("{label}: {b}"),
        Value::Number(n) => format!("{label}: {n}"),
        Value::String(s) => clamp_card(vec![format!("{label}: {}", clean_inline(s, 100))]),
        Value::Array(items) => {
            if items.is_empty() {
                return format!("{label}: empty");
            }
            let mut lines = vec![format!("{label} ({})", items.len())];
            let cap = MAX_CARD_LINES.saturating_sub(2);
            for item in items.iter().take(cap) {
                lines.push(format!("  {}", summarize_scalar(item)));
            }
            if items.len() > cap {
                lines.push(format!("  ... (+{} more)", items.len() - cap));
            }
            clamp_card(lines)
        }
        Value::Object(map) => {
            let mut lines = Vec::new();
            for (key, val) in map {
                if key == "command" || val.is_null() {
                    continue;
                }
                if lines.len() >= MAX_CARD_LINES - 1 {
                    let remaining = map
                        .iter()
                        .filter(|(k, v)| k.as_str() != "command" && !v.is_null())
                        .count()
                        .saturating_sub(lines.len());
                    if remaining > 0 {
                        lines.push(format!("... (+{remaining} more fields)"));
                    }
                    break;
                }
                lines.push(format!(
                    "{}: {}",
                    clean_inline(key, 24),
                    summarize_scalar(val)
                ));
            }
            if lines.is_empty() {
                format!("{label}: ok")
            } else {
                clamp_card(lines)
            }
        }
    }
}

fn summarize_scalar(value: &Value) -> String {
    match value {
        Value::Null => "none".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => clean_inline(s, 80),
        Value::Array(arr) => format!("{} item(s)", arr.len()),
        Value::Object(map) => {
            let mut preview = Vec::new();
            for (k, v) in map.iter().take(3) {
                if let Some(s) = v.as_str() {
                    preview.push(format!("{k}={}", clean_inline(s, 24)));
                } else if v.is_number() || v.is_boolean() {
                    preview.push(format!("{k}={v}"));
                }
            }
            if preview.is_empty() {
                format!("{} field(s)", map.len())
            } else {
                clean_inline(&preview.join(" "), 80)
            }
        }
    }
}

fn pick_str(value: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(text) = value.get(*key).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn pick_u64(value: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(num) = value.get(*key).and_then(Value::as_u64) {
            return Some(num);
        }
    }
    None
}

fn pick_f64(value: &Value, keys: &[&str]) -> Option<f64> {
    for key in keys {
        if let Some(num) = value.get(*key).and_then(Value::as_f64) {
            return Some(num);
        }
    }
    None
}

fn clean_inline(input: &str, max_chars: usize) -> String {
    let sanitized: String = input
        .chars()
        .map(|ch| {
            if ch.is_control() || ch == '\n' || ch == '\r' || ch == '\t' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let collapsed = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (idx, ch) in collapsed.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn clamp_card(mut lines: Vec<String>) -> String {
    if lines.is_empty() {
        return "ok".into();
    }
    if lines.len() > MAX_CARD_LINES {
        let extra = lines.len() - (MAX_CARD_LINES - 1);
        lines.truncate(MAX_CARD_LINES - 1);
        lines.push(format!("... (+{extra} more)"));
    }
    lines
        .into_iter()
        .map(|line| {
            if line.chars().count() > MAX_LINE_CHARS {
                let mut trimmed = String::new();
                for ch in line.chars().take(MAX_LINE_CHARS.saturating_sub(3)) {
                    trimmed.push(ch);
                }
                trimmed.push_str("...");
                trimmed
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn generic_fallback_never_dumps_raw_json_and_respects_line_cap() {
        let payload = json!({
            "command": "custom",
            "a": "one",
            "b": "two",
            "c": "three",
            "d": "four",
            "e": "five",
            "f": "six",
            "g": "seven",
            "nested": { "id": "n1", "ok": true }
        });
        let card = format_view_card("custom", &payload);
        assert!(card.lines().count() <= MAX_CARD_LINES);
        assert!(!card.contains('{'));
        assert!(!card.contains("\":"));
    }
}
