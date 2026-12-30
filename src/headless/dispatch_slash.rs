//! Headless slash-command execution, control commands, checkpoint inspection, and mailbox ops.

use std::{fs, io::Write, path::Path};

use serde_json::json;

use super::async_loop::write_cached_versioned_response;
use super::event_buffer::write_events;
use super::replay::{ReconnectEntry, ReplayState, RequestIdAdmission};
use super::views::{
    collect_resource_snapshot_at, compact_context_view, inspect_checkpoint, mailbox_slash_view,
    open_session_path, owner_workspace, recovery_view, resume_last_session_view,
    resume_session_view, serialized_agent_snapshot, serialized_resource_snapshot, session_gc_view,
    session_lifecycle_view, session_search_view_in,
};
use super::{HeadlessError, MAX_SLASH_RESUME_BYTES};
use crate::{
    b3::{HandoffRecord, unix_ms_to_rfc3339},
    core::{Agent, AgentError},
    protocol::{Command, StdioResponse},
    session::{SessionStore, unix_time_ms},
};

#[derive(Debug)]
pub(super) enum SlashExecution {
    Response(serde_json::Value),
    Cancel,
    Exit,
}

/// Turn a slash dispatcher projection into a terminal wire response. A
/// parsed-but-unowned command carries `accepted:false` in its local
/// projection; that is an operation failure, not a successful command. Keep
/// the action and owner message in the typed error while deliberately omitting
/// arbitrary arguments (which may contain filesystem paths or secrets).
pub(super) fn slash_execution_response(
    id: Option<String>,
    command: impl Into<String>,
    data: serde_json::Value,
    version: u16,
) -> StdioResponse {
    let command = command.into();
    if data.get("accepted").and_then(serde_json::Value::as_bool) == Some(false)
        && data["request_accepted"] != true
    {
        let action = data
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("request");
        let message = data
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("command is not executable in this host");
        return StdioResponse::error_with_code(
            id,
            command.clone(),
            "unsupported_command",
            format!("{command} {action}: {message}"),
        )
        .for_version(version);
    }
    StdioResponse::success(id, command, Some(data)).for_version(version)
}

/// Preserve the control-plane classification used by older clients when a
/// session maintenance command is syntactically recognized but lacks the
/// explicit source/destination pair.  The parser remains strict (so a host
/// cannot accidentally mutate the active session), while the transport
/// reports this as an unowned/unsupported maintenance operation rather than
/// leaking a path-bearing parser diagnostic.
pub(super) fn unsupported_session_maintenance_parse_error(
    error: &crate::slash::SlashError,
) -> Option<String> {
    match error {
        crate::slash::SlashError::MissingSessionPath { action }
            if matches!(*action, "fork" | "export" | "import") =>
        {
            Some(format!("session {action} requires source and destination"))
        }
        _ => None,
    }
}

#[derive(Debug)]
pub(super) struct SlashDispatchError {
    pub(super) code: &'static str,
    pub(super) message: String,
}

fn headless_layout_action(
    action: crate::slash::LayoutAction,
) -> Result<SlashExecution, SlashDispatchError> {
    use crate::synergy::bento::TabId;
    let paths = crate::config::ConfigPaths::discover().map_err(|error| SlashDispatchError {
        code: "layout_error",
        message: error.to_string(),
    })?;
    let tab = match &action {
        crate::slash::LayoutAction::Show { tab }
        | crate::slash::LayoutAction::Preset { tab }
        | crate::slash::LayoutAction::Reset { tab } => tab.unwrap_or(TabId::Project),
        crate::slash::LayoutAction::Save => TabId::Project,
    };
    let mut model =
        crate::config::load_layout(&paths, None, tab).map_err(|error| SlashDispatchError {
            code: "layout_error",
            message: error.to_string(),
        })?;
    let changed = match action {
        crate::slash::LayoutAction::Show { .. } => false,
        crate::slash::LayoutAction::Preset { .. } | crate::slash::LayoutAction::Reset { .. } => {
            model.reset();
            crate::config::reset_layout(&paths, None, tab).map_err(|error| SlashDispatchError {
                code: "layout_error",
                message: error.to_string(),
            })?
        }
        crate::slash::LayoutAction::Save => crate::config::save_layout(&paths, None, &model)
            .map_err(|error| SlashDispatchError {
                code: "layout_error",
                message: error.to_string(),
            })?,
    };
    Ok(SlashExecution::Response(json!({
        "command": "layout", "route": "local", "accepted": true,
        "tab": tab, "changed": changed, "action": action,
        "layout": {"ratios": model.ratios, "focused": model.focused, "collapsed": model.collapsed}
    })))
}

fn headless_pane_action(
    action: crate::slash::PaneAction,
) -> Result<SlashExecution, SlashDispatchError> {
    use crate::synergy::bento::TabId;
    let paths = crate::config::ConfigPaths::discover().map_err(|error| SlashDispatchError {
        code: "pane_error",
        message: error.to_string(),
    })?;
    let tab = TabId::Project;
    let mut model =
        crate::config::load_layout(&paths, None, tab).map_err(|error| SlashDispatchError {
            code: "pane_error",
            message: error.to_string(),
        })?;
    let changed = match action {
        crate::slash::PaneAction::Show => false,
        crate::slash::PaneAction::Focus { pane } => {
            if !model
                .preset()
                .panes
                .iter()
                .any(|spec| spec.id == pane && !spec.optional)
            {
                return Err(SlashDispatchError {
                    code: "pane_unavailable",
                    message: format!("pane `{pane}` is unavailable"),
                });
            }
            model.set_focused(Some(pane));
            true
        }
        crate::slash::PaneAction::Collapse { pane } => {
            if !model
                .preset()
                .panes
                .iter()
                .any(|spec| spec.id == pane && !spec.optional)
            {
                return Err(SlashDispatchError {
                    code: "pane_unavailable",
                    message: format!("pane `{pane}` is unavailable"),
                });
            }
            model.set_collapsed(pane, true);
            true
        }
        crate::slash::PaneAction::Expand { pane } => {
            if !model
                .preset()
                .panes
                .iter()
                .any(|spec| spec.id == pane && !spec.optional)
            {
                return Err(SlashDispatchError {
                    code: "pane_unavailable",
                    message: format!("pane `{pane}` is unavailable"),
                });
            }
            model.set_collapsed(pane, false);
            true
        }
        crate::slash::PaneAction::Toggle { pane } => {
            if !model
                .preset()
                .panes
                .iter()
                .any(|spec| spec.id == pane && !spec.optional)
            {
                return Err(SlashDispatchError {
                    code: "pane_unavailable",
                    message: format!("pane `{pane}` is unavailable"),
                });
            }
            model.toggle_collapsed(pane);
            true
        }
    };
    if changed {
        crate::config::save_layout(&paths, None, &model).map_err(|error| SlashDispatchError {
            code: "pane_error",
            message: error.to_string(),
        })?;
    }
    Ok(SlashExecution::Response(json!({
        "command": "pane", "route": "local", "accepted": true,
        "tab": tab, "changed": changed, "action": action,
        "layout": {"focused": model.focused, "collapsed": model.collapsed}
    })))
}

/// Resolve a slash approval through the agent-owned coordinator.  This adapter
/// is shared with the TUI so both transports use the same durable, fail-closed
/// owner rather than acknowledging a parsed command without taking action.
pub fn respond_to_slash_approval(
    agent: &mut Agent,
    id: &str,
    decision: crate::slash::ApproveDecision,
) -> Result<serde_json::Value, String> {
    let (decision, remember) = match decision {
        crate::slash::ApproveDecision::Once => (crate::approval::ApprovalDecision::Allow, false),
        crate::slash::ApproveDecision::Always => (crate::approval::ApprovalDecision::Allow, true),
        crate::slash::ApproveDecision::Deny => (crate::approval::ApprovalDecision::Deny, false),
    };
    let request = agent
        .respond_to_approval(crate::approval::ApprovalResponse {
            request_id: id.to_owned(),
            decision,
            remember,
            message: None,
        })
        .map_err(|error| error.to_string())?;
    Ok(json!({
        "command": "approve",
        "route": "local",
        "accepted": true,
        "approval_id": request.request_id,
        "turn_id": request.turn_id,
        "call_id": request.call_id,
        "tool": request.tool,
        "side_effect": request.side_effect,
        "policy_digest": request.policy_digest,
        "lease_id": request.lease_id,
        "decision": decision,
        "remember": remember,
    }))
}

/// User-facing `/approval` spelling for a configured policy mode. Modes that
/// `/approval` cannot select are reported by their policy name.
pub fn approval_mode_label(mode: crate::approval::ApprovalMode) -> String {
    use crate::approval::ApprovalMode as M;
    match mode {
        M::ReadOnly => "ask".into(),
        M::Always => "always".into(),
        M::Never => "never".into(),
        other => serde_json::to_value(other)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("{other:?}")),
    }
}

/// Execute the transport-independent portion of a slash command.  Commands
/// that inspect mutable agent state require a lock; view/runtime acknowledgements
/// deliberately do not, so they remain usable while a provider turn is busy.
pub(super) fn execute_headless_slash(
    agent: Option<&mut Agent>,
    command: crate::slash::SlashCommand,
) -> Result<SlashExecution, SlashDispatchError> {
    use crate::slash::SlashCommand;

    match command {
        SlashCommand::Project { action } => Ok(SlashExecution::Response(
            json!({ "command": "project", "action": action }),
        )),
        SlashCommand::Yolo { enabled } => {
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message: "yolo command cannot run while the agent is busy".into(),
                });
            };
            let mut policy = agent.configured_approval_policy().unwrap_or_default();
            // No argument toggles the current posture, as `/help yolo` says.
            let enabled = enabled.unwrap_or(policy.mode != crate::approval::ApprovalMode::Never);
            policy.mode = if enabled {
                crate::approval::ApprovalMode::Never
            } else {
                crate::approval::ApprovalMode::ReadOnly
            };
            agent.set_approval_policy(policy);
            Ok(SlashExecution::Response(
                json!({ "command": "yolo", "enabled": enabled }),
            ))
        }
        SlashCommand::Approval { mode } => {
            let mode = mode.map(|mode| mode.to_ascii_lowercase());
            if let Some(mode) = &mode
                && !matches!(mode.as_str(), "ask" | "always" | "never")
            {
                return Err(SlashDispatchError {
                    code: "invalid_approval_mode",
                    message: "approval mode must be ask, always, or never".into(),
                });
            }
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message: "approval command cannot run while the agent is busy".into(),
                });
            };
            let mut policy = agent.configured_approval_policy().unwrap_or_default();
            let Some(mode) = mode else {
                // Display only: an omitted mode never changes the policy.
                return Ok(SlashExecution::Response(json!({
                    "command": "approval",
                    "mode": approval_mode_label(policy.mode),
                    "policy_mode": policy.mode,
                    "changed": false,
                })));
            };
            policy.mode = match mode.as_str() {
                "ask" => crate::approval::ApprovalMode::ReadOnly,
                "always" => crate::approval::ApprovalMode::Always,
                _ => crate::approval::ApprovalMode::Never,
            };
            agent.set_approval_policy(policy);
            Ok(SlashExecution::Response(
                json!({ "command": "approval", "mode": mode, "changed": true }),
            ))
        }
        SlashCommand::Reasoning { level } => {
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message: "reasoning command cannot run while the agent is busy".into(),
                });
            };
            if let Some(level) = level {
                agent
                    .set_reasoning_effort((level != "default").then_some(level))
                    .map_err(|error| SlashDispatchError {
                        code: "reasoning_error",
                        message: error.to_string(),
                    })?;
            }
            let choices = agent
                .reasoning_choices()
                .map_err(|error| SlashDispatchError {
                    code: "reasoning_error",
                    message: error.to_string(),
                })?;
            Ok(SlashExecution::Response(json!({
                "command": "reasoning",
                "reasoning_effort": agent.reasoning_effort(),
                "choices": choices,
            })))
        }
        SlashCommand::Help { topic } => {
            let text = crate::slash::help(topic.as_deref()).ok_or_else(|| SlashDispatchError {
                code: "unknown_help_topic",
                message: "unknown help topic; use /help for available commands".into(),
            })?;
            Ok(SlashExecution::Response(json!({
                "command": "help",
                "text": text,
            })))
        }
        SlashCommand::Model { name } => {
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message: "model command cannot run while the agent is busy".into(),
                });
            };
            if let Some(name) = name {
                agent
                    .set_model(Some(name.clone()))
                    .map_err(|error| SlashDispatchError {
                        code: "model_error",
                        message: error.to_string(),
                    })?;
            }
            Ok(SlashExecution::Response(json!({
                "command": "model",
                "model": agent.snapshot().model,
            })))
        }
        SlashCommand::Models => {
            let agent = agent.ok_or_else(|| SlashDispatchError {
                code: "agent_required",
                message: "models requires an Agent".into(),
            })?;
            let value =
                crate::slash_actions::models_value(agent).map_err(|error| SlashDispatchError {
                    code: "model_catalog_error",
                    message: error.to_string(),
                })?;
            Ok(SlashExecution::Response(value))
        }
        SlashCommand::Doctor => {
            let value = crate::config::doctor_value(None).map_err(|error| SlashDispatchError {
                code: "doctor_error",
                message: error.to_string(),
            })?;
            Ok(SlashExecution::Response(value))
        }
        SlashCommand::Status => {
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message: "status snapshot is temporarily unavailable".into(),
                });
            };
            Ok(SlashExecution::Response(
                serialized_agent_snapshot(agent).map_err(|error| SlashDispatchError {
                    code: "serialization_error",
                    message: error.to_string(),
                })?,
            ))
        }
        SlashCommand::History { limit } => {
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message: "history is temporarily unavailable while the agent is busy".into(),
                });
            };
            let limit = limit.unwrap_or(20).clamp(1, 128);
            let total = agent.history_len();
            let start = total.saturating_sub(limit);
            let entries = agent
                .iter_history_views()
                .skip(start)
                .map(|turn| {
                    json!({
                        "id": turn.id(),
                        "role": turn.role(),
                        "content": bound_slash_text(turn.content(), 4096),
                    })
                })
                .collect::<Vec<_>>();
            Ok(SlashExecution::Response(json!({
                "command": "history",
                "entries": entries,
            })))
        }
        SlashCommand::Resources { path } => {
            match collect_resource_snapshot_at(path.as_deref(), &owner_workspace(agent.as_deref())?)
            {
                Ok(snapshot) => Ok(SlashExecution::Response(json!({
                    "command": "resources",
                    "accepted": true,
                    "snapshot": serialized_resource_snapshot(snapshot).map_err(|error| {
                        SlashDispatchError {
                            code: "serialization_error",
                            message: error.to_string(),
                        }
                    })?,
                }))),
                Err(error) => Err(SlashDispatchError {
                    code: "resource_error",
                    message: error.to_string(),
                }),
            }
        }
        SlashCommand::Layout { action } => headless_layout_action(action),
        SlashCommand::Pane { action } => headless_pane_action(action),
        SlashCommand::Dashboard => Ok(SlashExecution::Response(json!({
            "command": "dashboard",
            "tui_only": true,
        }))),
        SlashCommand::Ssh { action } => Ok(SlashExecution::Response(json!({
            "command": "ssh",
            "action": action.unwrap_or_else(|| "status".into()),
            "tui_only": true,
        }))),
        SlashCommand::Clear => Ok(SlashExecution::Response(json!({
            "command": "clear",
            "cleared": true,
            "durable_session": true,
        }))),
        SlashCommand::Trajectory => {
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message: "trajectory is temporarily unavailable while the agent is busy".into(),
                });
            };
            let trajectory = if agent.session().is_slab_backed() {
                crate::trajectory::Trajectory::from_turn_views(agent.iter_history_views(), None)
            } else {
                let history = agent
                    .selected_history()
                    .map_err(|error| SlashDispatchError {
                        code: "session_error",
                        message: error.to_string(),
                    })?;
                crate::trajectory::Trajectory::from_turns(&history, None)
            };
            Ok(SlashExecution::Response(trajectory.summary_json()))
        }
        SlashCommand::Cancel => Ok(SlashExecution::Cancel),
        SlashCommand::Exit => Ok(SlashExecution::Exit),
        SlashCommand::Session { action } => match action {
            crate::slash::SessionAction::New => Err(SlashDispatchError {
                code: "session_new_owner_required",
                message: "new session requires the asynchronous durable project owner".into(),
            }),
            crate::slash::SessionAction::List => session_lifecycle_view(
                &crate::slash::SessionAction::List,
                agent.as_deref().map(|value| value.session().path()),
            )
            .map(SlashExecution::Response)
            .map_err(|message| SlashDispatchError {
                code: "session_list_failed",
                message,
            }),
            crate::slash::SessionAction::Search { query } => {
                let directory = agent
                    .as_deref()
                    .and_then(|value| value.session().path().parent())
                    .ok_or_else(|| SlashDispatchError {
                        code: "session_search_owner",
                        message: "session search requires an active session owner".into(),
                    })?;
                session_search_view_in(directory, &query)
                    .map(SlashExecution::Response)
                    .map_err(|message| SlashDispatchError {
                        code: "session_search_failed",
                        message,
                    })
            }
            crate::slash::SessionAction::Open { path } => {
                let Some(agent) = agent else {
                    return Err(SlashDispatchError {
                        code: "agent_busy",
                        message: "session cannot be opened while the agent is busy".into(),
                    });
                };
                open_session_path(agent, &path)
                    .map(SlashExecution::Response)
                    .map_err(|message| SlashDispatchError {
                        code: "session_open_failed",
                        message,
                    })
            }
            crate::slash::SessionAction::ResumeLast => {
                let Some(agent) = agent else {
                    return Err(SlashDispatchError {
                        code: "agent_busy",
                        message: "session resume-last requires the session owner".into(),
                    });
                };
                resume_last_session_view(agent)
                    .map(SlashExecution::Response)
                    .map_err(|message| SlashDispatchError {
                        code: "session_resume_failed",
                        message,
                    })
            }
            action @ (crate::slash::SessionAction::Agents
            | crate::slash::SessionAction::Inspect { .. }
            | crate::slash::SessionAction::Fork { .. }
            | crate::slash::SessionAction::Export { .. }
            | crate::slash::SessionAction::Import { .. }
            | crate::slash::SessionAction::Migrate { .. }
            | crate::slash::SessionAction::Archive { .. }
            | crate::slash::SessionAction::Unarchive { .. }
            | crate::slash::SessionAction::Delete { .. }
            | crate::slash::SessionAction::RetireMailbox { .. }
            | crate::slash::SessionAction::Queue { .. }) => {
                let active_path = agent.as_deref().map(|value| value.session().path());
                session_lifecycle_view(&action, active_path)
                    .map(SlashExecution::Response)
                    .map_err(|message| SlashDispatchError {
                        code: "session_lifecycle_failed",
                        message,
                    })
            }
            crate::slash::SessionAction::Gc { policy } => {
                let Some(agent) = agent else {
                    return Err(SlashDispatchError {
                        code: "agent_busy",
                        message: "session gc is unavailable while the agent is busy".into(),
                    });
                };
                session_gc_view(agent, &policy)
                    .map(SlashExecution::Response)
                    .map_err(|message| SlashDispatchError {
                        code: "session_gc_failed",
                        message,
                    })
            }
        },
        SlashCommand::Recovery { action } => {
            let agent = agent.ok_or_else(|| SlashDispatchError {
                code: "agent_busy",
                message: "recovery requires the idle session owner".into(),
            })?;
            recovery_view(agent, &action)
                .map(SlashExecution::Response)
                .map_err(|message| SlashDispatchError {
                    code: "recovery_failed",
                    message,
                })
        }
        SlashCommand::Mailbox { action } => {
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message: "mailbox command requires the session owner".into(),
                });
            };
            mailbox_slash_view(agent, &action)
                .map(SlashExecution::Response)
                .map_err(|message| SlashDispatchError {
                    code: "mailbox_failed",
                    message,
                })
        }
        SlashCommand::Resume { sequence } => {
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message: "session replay is temporarily unavailable while the agent is busy"
                        .into(),
                });
            };
            resume_session_view(agent, sequence)
                .map(SlashExecution::Response)
                .map_err(|message| SlashDispatchError {
                    code: "resume_error",
                    message,
                })
        }
        SlashCommand::Compact => {
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message:
                        "context compaction is temporarily unavailable while the agent is busy"
                            .into(),
                });
            };
            compact_context_view(agent)
                .map(SlashExecution::Response)
                .map_err(|message| SlashDispatchError {
                    code: "compact_error",
                    message,
                })
        }
        SlashCommand::Diff { path } => {
            crate::slash_actions::diff_value_for_agent(agent.as_deref(), path.as_deref())
                .map(|mut data| {
                    if let Some(object) = data.as_object_mut() {
                        object.insert("route".into(), json!("local"));
                        object.insert("accepted".into(), json!(true));
                    }
                    SlashExecution::Response(data)
                })
                .map_err(|error| SlashDispatchError {
                    code: "diff_error",
                    message: error.to_string(),
                })
        }
        SlashCommand::Attach { path } => {
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message: "attachment staging is unavailable while the agent is busy".into(),
                });
            };
            crate::slash_actions::attach_value(agent, &path)
                .map(SlashExecution::Response)
                .map_err(|error| SlashDispatchError {
                    code: "attachment_error",
                    message: error.to_string(),
                })
        }
        SlashCommand::Approve { id, decision } => {
            let Some(agent) = agent else {
                return Err(SlashDispatchError {
                    code: "agent_busy",
                    message: "approval response is temporarily unavailable while the agent is busy"
                        .into(),
                });
            };
            respond_to_slash_approval(agent, &id, decision)
                .map(SlashExecution::Response)
                .map_err(|message| SlashDispatchError {
                    code: "approval_error",
                    message,
                })
        }
        SlashCommand::Worktree { action } => Ok(SlashExecution::Response(json!({
            "command": "worktree",
            "route": "local",
            "action": action,
            "message": "layer-2 worktree sub-tabs are owned by the interactive TUI host",
        }))),
    }
}

pub(super) fn bound_slash_text(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes.min(value.len());
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

/// Answer one typed connection command.
///
/// The wire mapping is deliberately one-to-one with the outcome: an applied or
/// repeated command carries the committed snapshot, a rejection carries a
/// typed code and **no** data, and an uncertain commit says so instead of
/// claiming either.  Nothing here reads a token: `select` manages a non-secret
/// reference, and `status` reports the running selection.
fn connection_response(
    agent: &mut Agent,
    request: crate::protocol::ConnectionRequest,
) -> StdioResponse {
    use crate::protocol::{ConnectionAction, ConnectionRequest};
    let ConnectionRequest {
        id,
        session_id,
        connection,
        ..
    } = request;
    let id = Some(id);
    let owner = agent.owner_label().to_owned();
    // The session id is a read-only fence: a command addressed to another
    // session must not reach this owner.
    if session_id != agent.session().session_id() {
        return StdioResponse::error_with_code(
            id,
            "connection",
            "connection_stale",
            "this session is not the one addressed by the command",
        );
    }
    match connection {
        ConnectionAction::Status { .. } => {
            let selection = match agent.selection_state() {
                Ok(selection) => selection,
                Err(error) => {
                    return StdioResponse::error_with_code(
                        id,
                        "connection",
                        error.code(),
                        error.to_string(),
                    );
                }
            };
            StdioResponse::success(
                id,
                "connection",
                Some(json!({
                    "outcome": "status",
                    "owner": owner,
                    "session_id": agent.session().session_id(),
                    "selection_revision": agent.selection_revision(),
                    "selection": selection,
                    // A reason the owner cannot serve new inference right now;
                    // absent means nothing is blocked.
                    "blocked_reason": match agent.phase() {
                        crate::core::AgentPhase::Running => Some("a turn is running"),
                        crate::core::AgentPhase::Closed => Some("this owner is closed"),
                        crate::core::AgentPhase::Idle => None,
                    },
                })),
            )
        }
        ConnectionAction::Select {
            owner: _,
            profile,
            model,
            expected_selection_revision,
        } => {
            // The host builds the candidate; a headless client never supplies a
            // backend, only the profile and model it wants selected.
            let candidate = match crate::core::connection_candidate(&profile, model.as_deref()) {
                Ok(candidate) => candidate,
                Err(error) => {
                    return StdioResponse::error_with_code(
                        id,
                        "connection",
                        "connection_invalid",
                        error.to_string(),
                    );
                }
            };
            let candidate = crate::core::ConnectionSelection {
                owner_id: owner.clone(),
                profile: profile.clone(),
                model: model.clone(),
                expected_selection_revision: Some(expected_selection_revision),
                backend: candidate,
            };
            match agent.select_connection(candidate) {
                Ok(crate::core::ConnectionSelectionOutcome::Applied {
                    selection_revision,
                    snapshot,
                }) => StdioResponse::success(
                    id,
                    "connection",
                    Some(json!({
                        "outcome": "applied",
                        "owner": owner,
                        "session_id": agent.session().session_id(),
                        "selection_revision": selection_revision,
                        "selection": snapshot,
                    })),
                ),
                Ok(crate::core::ConnectionSelectionOutcome::Rejected { code, detail }) => {
                    StdioResponse::error_with_code(id, "connection", code.as_str(), detail)
                }
                Err(AgentError::Session(error)) => {
                    // An append that failed on I/O may or may not have landed,
                    // so this is the one case that is neither applied nor
                    // rejected; the owner keeps its old connection and a retry
                    // of the same ID only re-reads this answer.
                    StdioResponse::error_with_code(
                        id,
                        "connection",
                        "connection_commit_uncertain",
                        error.to_string(),
                    )
                }
                Err(error) => StdioResponse::error_with_code(
                    id,
                    "connection",
                    error.code(),
                    error.to_string(),
                ),
            }
        }
    }
}

/// Commands the async host answers inline under the session lock because
/// they neither start runtime work nor switch the owned session.
pub(super) fn handle_command<W: Write>(
    agent: &mut Agent,
    id: Option<String>,
    command: Command,
    output: &mut W,
    event_sequence: &mut u64,
    replay: &mut ReplayState,
    request_version: u16,
) -> Result<(), HeadlessError> {
    let name = crate::protocol::command_name(&command);
    match command {
        Command::Connection(request) => {
            let response = connection_response(agent, request);
            write_cached_versioned_response(output, response, request_version, replay)?;
        }
        Command::Handoff {
            to,
            summary,
            artifacts,
        } => {
            let from = std::env::var("ZENPI_AGENT_ID").unwrap_or_else(|_| "zenpi".into());
            let now = unix_time_ms();
            let recipient = to.unwrap_or_else(|| "broadcast".into());
            let claim_id = id.clone().unwrap_or_else(|| format!("claim-{now}"));
            let handoff = HandoffRecord::new(
                from,
                recipient,
                claim_id,
                summary,
                artifacts,
                agent.session().session_id().to_owned(),
                unix_ms_to_rfc3339(now),
            );
            match handoff {
                Ok(handoff) => match agent.append_handoff_record(handoff.clone()) {
                    Ok(()) => {
                        // The handoff lifecycle marker belongs to this
                        // operation and must precede its acknowledgement.
                        write_events(agent, output, event_sequence, id.clone(), replay)?;
                        write_cached_versioned_response(
                            output,
                            StdioResponse::success(
                                id.clone(),
                                name,
                                Some(json!({"accepted": true, "handoff": handoff})),
                            ),
                            request_version,
                            replay,
                        )?;
                    }
                    Err(error) => {
                        // Drain any marker produced before a persistence
                        // failure, then expose the terminal error.
                        write_events(agent, output, event_sequence, id.clone(), replay)?;
                        write_cached_versioned_response(
                            output,
                            StdioResponse::error_with_code(
                                id,
                                name,
                                error.code(),
                                error.to_string(),
                            ),
                            request_version,
                            replay,
                        )?;
                    }
                },
                Err(error) => write_cached_versioned_response(
                    output,
                    StdioResponse::error_with_code(id, name, "handoff_error", error.to_string()),
                    request_version,
                    replay,
                )?,
            }
        }
        Command::Resume {
            path: None,
            from_sequence: None,
        } => write_cached_versioned_response(
            output,
            StdioResponse::success(id, name, Some(serialized_agent_snapshot(agent)?)),
            request_version,
            replay,
        )?,
        other => unreachable!(
            "async host dispatches {} before the inline owner",
            crate::protocol::command_name(&other)
        ),
    }
    Ok(())
}

pub(super) fn checkpoint_response(
    agent: &Agent,
    request: &crate::protocol::CheckpointRequest,
    id: Option<String>,
    name: impl Into<String>,
    replay: &mut ReplayState,
) -> Result<StdioResponse, HeadlessError> {
    use crate::protocol::CheckpointRequest;
    let name = name.into();
    let cursor = match request {
        CheckpointRequest::Inspect => None,
        CheckpointRequest::Acknowledge { cursor } | CheckpointRequest::Replay { cursor, .. } => {
            Some(cursor)
        }
    };
    if let Some(cursor) = cursor
        && (cursor.session_id != agent.session().session_id()
            || cursor.next_sequence > agent.session().next_sequence())
    {
        return Ok(StdioResponse::error_with_code(
            id,
            name,
            "checkpoint_cursor_invalid",
            "cursor belongs to another session or is ahead of the durable journal",
        ));
    }
    let data = match request {
        CheckpointRequest::Inspect => {
            let mut value = serde_json::to_value(inspect_checkpoint(agent))?;
            // A transcript-only view has no transport owner. Advertise these
            // capabilities only on the host holding the durable replay WAL.
            value["reconnect_supported"] = json!(replay.journal.is_some());
            value["acknowledgement_supported"] = json!(replay.journal.is_some());
            value["acknowledged_next_sequence"] = json!(replay.acknowledged);
            value["transport"] = json!({
                "cursor_scope": "outbound_events", "session_id": agent.session().session_id(),
                "next_sequence": replay.next_sequence, "owner_epoch": replay.owner_epoch,
                "first_available_sequence": replay.events.front().map(|(sequence, _)| sequence),
                "unknown_requests": replay.unknown.len(),
            });
            value
        }
        CheckpointRequest::Acknowledge { cursor } => {
            let acknowledged = replay.acknowledged.max(cursor.next_sequence);
            replay.persist(ReconnectEntry::Acknowledged {
                next_sequence: acknowledged,
            })?;
            replay.acknowledged = acknowledged;
            json!({ "cursor_scope": "session_journal", "session_id": cursor.session_id, "acknowledged_next_sequence": acknowledged })
        }
        CheckpointRequest::Replay { cursor, limit } => {
            let mut records = Vec::new();
            let mut bytes = 0;
            let mut next = cursor.next_sequence;
            let mut gap = false;
            for record in agent
                .session()
                .records()
                .iter()
                .filter(|record| record.sequence >= cursor.next_sequence)
            {
                if records.len() >= usize::from(*limit) {
                    break;
                }
                let size = serde_json::to_vec(record)?.len();
                if bytes + size > MAX_SLASH_RESUME_BYTES {
                    if records.is_empty() {
                        next = record.sequence.saturating_add(1);
                        gap = true;
                    }
                    break;
                }
                gap |= record.sequence != next;
                next = record.sequence.saturating_add(1);
                bytes += size;
                records.push(record);
            }
            gap |= next < agent.session().next_sequence() && records.is_empty();
            json!({
                "cursor_scope": "session_journal", "cursor": { "session_id": cursor.session_id, "next_sequence": next },
                "records": records, "replay_gap": gap, "has_more": next < agent.session().next_sequence(),
            })
        }
    };
    Ok(StdioResponse::success(id, name, Some(data)))
}

pub(super) fn mailbox_response(
    agent: &mut Agent,
    request: &crate::protocol::MailboxRequest,
    id: Option<String>,
    name: impl Into<String>,
) -> StdioResponse {
    let name = name.into();
    match execute_mailbox(agent, request) {
        Ok(data) => StdioResponse::success(id, name, Some(data)),
        Err(error) => StdioResponse::error_with_code(id, name, "mailbox_error", error.to_string()),
    }
}

pub(super) fn execute_mailbox(
    agent: &mut Agent,
    request: &crate::protocol::MailboxRequest,
) -> Result<serde_json::Value, crate::session::SessionError> {
    use crate::protocol::{MailboxOutcome, MailboxRequest};
    use crate::session::{MailboxAction, SessionError, SessionMailbox};
    let session = agent.session();
    let now = unix_time_ms();
    if let MailboxRequest::Send {
        recipient_session_id,
        message_id,
        text,
        ttl_ms,
    } = request
    {
        // Only clean journals registered beside the active session are
        // addressable. Neither a wire path nor a sender identity is trusted.
        let directory = session.path().parent().unwrap_or_else(|| Path::new("."));
        let matches: Vec<_> = crate::session::list_sessions(directory)?
            .into_iter()
            .filter(|summary| &summary.session_id == recipient_session_id)
            .collect();
        if matches.len() != 1 {
            return Err(SessionError::InvalidRecord(
                "recipient is missing or ambiguous in this session directory".into(),
            ));
        }
        let mailbox = SessionMailbox::open(&matches[0].path)?;
        let message = mailbox.enqueue(session, message_id, json!({"text": text}), *ttl_ms, now)?;
        return Ok(
            json!({"message_id": message.digest, "message": message, "execution_started": false}),
        );
    }
    let mailbox = SessionMailbox::open(session.path())?;
    if let MailboxRequest::Receive {
        after_sequence,
        limit,
    } = request
    {
        let page = mailbox.list(session, *after_sequence, usize::from(*limit).min(64), now)?;
        let messages: Vec<_> = page
            .messages
            .iter()
            .map(|message| json!({ "message_id": message.digest, "message": message }))
            .collect();
        return Ok(json!({"messages": messages, "next_sequence": page.next_sequence}));
    }
    let message_id = match request {
        MailboxRequest::Acknowledge { message_id }
        | MailboxRequest::Claim { message_id }
        | MailboxRequest::Complete { message_id, .. } => message_id,
        _ => unreachable!("send/receive already handled"),
    };
    let message = mailbox.find_message(session, message_id, now)?;
    if let MailboxRequest::Claim { .. } = request {
        let workspace = fs::canonicalize(&session.header().cwd)
            .map_err(SessionError::Io)?
            .display()
            .to_string();
        let updated = agent
            .claim_live_mailbox(&workspace, Some(&message.digest), now, 30_000)
            .map_err(|error| SessionError::InvalidRecord(error.to_string()))?
            .filter(|claimed| claimed.digest == message.digest)
            .ok_or_else(|| {
                SessionError::InvalidRecord("live owner could not claim mailbox request".into())
            })?;
        return Ok(json!({
            "message_id": updated.digest,
            "message": updated,
            "execution_started": false,
            "live_owner": true
        }));
    }
    if let MailboxRequest::Complete {
        outcome, result, ..
    } = request
    {
        let sender_path = crate::session::list_sessions(
            session.path().parent().unwrap_or_else(|| Path::new(".")),
        )?
        .into_iter()
        .find(|summary| summary.session_id == message.sender_session_id)
        .map(|summary| summary.path)
        .ok_or_else(|| SessionError::InvalidRecord("sender session is unavailable".into()))?;
        let sender = SessionStore::open_existing(sender_path)?;
        let workspace = fs::canonicalize(&session.header().cwd)
            .map_err(SessionError::Io)?
            .display()
            .to_string();
        let succeeded = matches!(outcome, MailboxOutcome::Succeeded);
        let payload = json!({"outcome": outcome, "result": result});
        let (updated, reply) = agent
            .finish_live_mailbox_with_reply(
                &sender,
                &workspace,
                &message.digest,
                payload,
                succeeded,
                now,
                30_000,
            )
            .map_err(|error| SessionError::InvalidRecord(error.to_string()))?;
        return Ok(json!({
            "message_id": updated.digest,
            "message": updated,
            "reply": reply,
            "execution_started": false,
            "live_owner": true
        }));
    }
    let action = match request {
        MailboxRequest::Acknowledge { .. } => MailboxAction::Acknowledge,
        MailboxRequest::Claim { .. } => MailboxAction::Claim {
            token: format!("headless-{}", message.digest),
        },
        MailboxRequest::Complete {
            outcome, result, ..
        } => {
            let token = message.claim_token.clone().ok_or_else(|| {
                SessionError::InvalidRecord("message must be claimed before completion".into())
            })?;
            let result = json!({"outcome": outcome, "result": result});
            match outcome {
                MailboxOutcome::Succeeded => MailboxAction::Complete { token, result },
                MailboxOutcome::Failed | MailboxOutcome::Abandoned => MailboxAction::Fail {
                    token,
                    error: result,
                },
            }
        }
        _ => unreachable!("send/receive already handled"),
    };
    let updated = mailbox.update(
        session,
        &message.sender_session_id,
        &message.request_id,
        action,
        now,
    )?;
    Ok(json!({"message_id": updated.digest, "message": updated, "execution_started": false}))
}

pub(super) fn admission_error(
    id: Option<String>,
    command: String,
    admission: RequestIdAdmission,
) -> StdioResponse {
    let (code, message) = match admission {
        RequestIdAdmission::UnknownOutcome => (
            "unknown_outcome",
            "previous owner stopped without a durable result; execution was not retried; inspect effects and explicitly retry with a new ID or abandon",
        ),
        RequestIdAdmission::ReplayExpired => (
            "request_replay_expired",
            "request completed but its response left the bounded replay window; execution was not repeated",
        ),
        RequestIdAdmission::LedgerFull => (
            "request_ledger_full",
            "durable request ledger is full; execution was not admitted; start a new session",
        ),
        _ => unreachable!("normal admission is handled by the dispatcher"),
    };
    StdioResponse::error_with_code(id, command, code, message)
}
