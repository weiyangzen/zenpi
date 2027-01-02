//! Zenwork chat history hydration & WORM-safe fork/rewind (`ZPP-027`, Issue `#29` P0-3).
//!
//! Allows a desktop host like Zenwork to seed an existing conversation transcript
//! (text, reasoning + opaque signature, tool calls, tool results, attachments,
//! and prior compaction summary) into a `zenpi` session via `hydrate_history` /
//! `import_history`, and to branch (`fork`) or rewind (`rewind` / `truncate_after`)
//! to any prior `turn_id` strictly via `SessionTree` active-leaf selection (`0`
//! `ftruncate` on WORM `.slab` extents!).
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::InputAttachment;
use crate::core::{AgentError, Turn, TurnRole};
use crate::session::SessionStore;

pub const MAX_HYDRATE_MESSAGES: usize = 2_048;

/// Standardized host chat-history message accepted by `hydrate_history` / `import_history`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HydrateMessage {
    #[serde(default)]
    pub id: Option<String>,
    pub role: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub created_at_ms: Option<u64>,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub reasoning_signature: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<HydrateToolCall>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_success: Option<bool>,
    #[serde(default)]
    pub attachments: Vec<InputAttachment>,
    #[serde(default)]
    pub metadata: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HydrateToolCall {
    pub call_id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
}

/// Request payload for `hydrate_history` / `import_history`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HydrateHistoryRequest {
    #[serde(default)]
    pub messages: Vec<HydrateMessage>,
    #[serde(default)]
    pub compaction_summary: Option<String>,
    #[serde(default)]
    pub replace_existing: bool,
}

/// Receipt returned after hydrating host history into a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HydrateHistoryReceipt {
    pub session_id: String,
    pub imported_turns: usize,
    pub compaction_seeded: bool,
    pub active_leaf: Option<String>,
    pub last_turn_id: Option<String>,
}

/// Receipt returned by WORM-safe `fork` / `rewind` / `truncate_after`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionBranchReceipt {
    pub session_id: String,
    pub target_turn_id: String,
    pub active_leaf: String,
    pub visible_turns: usize,
    pub worm_preserved: bool,
}

/// Receipt returned by non-destructive independent `fork` (`destination` / `new_session: true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndependentForkReceipt {
    pub session_id: String,
    pub parent_session_id: String,
    pub destination: String,
    pub target_turn_id: String,
    pub active_leaf: String,
    pub visible_turns: usize,
    pub worm_preserved: bool,
    pub forked_independent: bool,
}

fn parse_role(raw: &str) -> Result<TurnRole, AgentError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "system" => Ok(TurnRole::System),
        "user" => Ok(TurnRole::User),
        "assistant" => Ok(TurnRole::Assistant),
        "tool" | "tool_result" => Ok(TurnRole::Tool),
        other => Err(AgentError::InvalidTurn(format!(
            "unsupported hydrate message role `{other}`"
        ))),
    }
}

/// Translate and append standardized Zenwork messages + optional compaction
/// summary into `session`. Preserves `SessionTree` lineage cleanly.
pub fn hydrate_session_history(
    session: &mut SessionStore,
    request: &HydrateHistoryRequest,
) -> Result<HydrateHistoryReceipt, AgentError> {
    if request.messages.len() > MAX_HYDRATE_MESSAGES {
        return Err(AgentError::InvalidTurn(format!(
            "hydrate_history exceeds maximum of {MAX_HYDRATE_MESSAGES} messages"
        )));
    }
    if request.replace_existing && !session.turns().is_empty() {
        // WORM-safe replacement: enable SessionTree and select root (`None`) so
        // previous branches stay immutable on disk while the hydrated transcript
        // begins a fresh active branch.
        session.enable_tree(crate::session_tree::TreeLimits::default(), &|| false)?;
        session.select_tree_leaf(None, &|| false)?;
    }

    let mut imported_turns = 0usize;
    let mut last_turn_id: Option<String> = None;

    for (idx, msg) in request.messages.iter().enumerate() {
        let role = parse_role(&msg.role)?;
        let turn_id = msg
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("hydrated-{}-{idx}", session.session_id()));

        let mut turn = Turn::new(turn_id.clone(), role, msg.content.clone());
        if let Some(ts) = msg.created_at_ms {
            turn.created_at_ms = ts;
        }
        if let Some(prev) = &last_turn_id {
            turn.parent_id = Some(prev.clone());
        }

        let mut meta = match &msg.metadata {
            Some(Value::Object(map)) => Value::Object(map.clone()),
            _ => json!({}),
        };
        if let Some(obj) = meta.as_object_mut() {
            obj.insert("hydrated".into(), Value::Bool(true));
            if let Some(model) = &msg.model {
                obj.insert("model".into(), Value::String(model.clone()));
            }
            if let Some(reasoning) = &msg.reasoning
                && !reasoning.is_empty()
            {
                let mut ann = json!({
                    "type": "reasoning",
                    "text": reasoning,
                });
                if let Some(sig) = &msg.reasoning_signature {
                    ann["signature"] = Value::String(sig.clone());
                }
                obj.insert("annotations".into(), Value::Array(vec![ann]));
            }
            if !msg.tool_calls.is_empty() {
                let calls: Vec<Value> = msg
                    .tool_calls
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c.call_id,
                            "name": c.name,
                            "arguments": if c.arguments.is_object() {
                                c.arguments.clone()
                            } else {
                                json!({})
                            },
                        })
                    })
                    .collect();
                obj.insert("tool_calls".into(), Value::Array(calls));
            }
            if role == TurnRole::Tool {
                if let Some(cid) = &msg.tool_call_id {
                    obj.insert("call_id".into(), Value::String(cid.clone()));
                }
                if let Some(tname) = &msg.tool_name {
                    obj.insert("tool".into(), Value::String(tname.clone()));
                }
                if let Some(ok) = msg.tool_success {
                    obj.insert("success".into(), Value::Bool(ok));
                }
            }
            if !msg.attachments.is_empty() {
                let refs: Vec<Value> = msg
                    .attachments
                    .iter()
                    .filter_map(|a| serde_json::to_value(a).ok())
                    .collect();
                obj.insert("attachments".into(), Value::Array(refs));
            }
        }
        turn.metadata = Some(meta);
        turn.validate()?;
        session.append_turn(turn)?;
        last_turn_id = Some(turn_id);
        imported_turns += 1;
    }

    let mut compaction_seeded = false;
    if let Some(summary) = request
        .compaction_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let seq = session.next_sequence();
        session.append_event(json!({
            "type": "compaction_hydrated",
            "summary": summary,
            "boundary_sequence": seq,
            "imported_turns": imported_turns,
        }))?;
        compaction_seeded = true;
    }

    let active_leaf = session.active_tree_leaf().map(str::to_owned);

    Ok(HydrateHistoryReceipt {
        session_id: session.session_id().to_owned(),
        imported_turns,
        compaction_seeded,
        active_leaf,
        last_turn_id,
    })
}

/// WORM-safe rewind / truncate_after / fork-in-place via `SessionTree` active leaf.
/// Never truncates (`0` `ftruncate`) underlying `.jsonl` or `.slab` files!
pub fn rewind_session_to_turn(
    session: &mut SessionStore,
    target_turn_id: &str,
) -> Result<SessionBranchReceipt, AgentError> {
    if target_turn_id.trim().is_empty() {
        return Err(AgentError::InvalidTurn(
            "target turn_id must not be empty".into(),
        ));
    }
    session.enable_tree(crate::session_tree::TreeLimits::default(), &|| false)?;
    let entry_id = session
        .tree_entry_id_for_turn(target_turn_id)
        .map(str::to_owned)
        .ok_or_else(|| {
            AgentError::InvalidTurn(format!("turn_id `{target_turn_id}` not found in session"))
        })?;
    session.select_tree_leaf(Some(&entry_id), &|| false)?;
    let visible_turns = session.selected_tree_turns(&|| false)?.len();
    Ok(SessionBranchReceipt {
        session_id: session.session_id().to_owned(),
        target_turn_id: target_turn_id.to_owned(),
        active_leaf: entry_id,
        visible_turns,
        worm_preserved: true,
    })
}
