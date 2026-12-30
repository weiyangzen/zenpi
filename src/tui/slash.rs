//! Slash command dispatch, approval response routing, and bounded transcript
//! formatters for the v4 TUI (`ZPT-009`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::approval::{
    ApprovalCoordinator, ApprovalDecision, ApprovalError, ApprovalMode, ApprovalResponse,
};
use crate::core::btw::{BtwEngine, BtwHandle, BtwRunnerFn};
use crate::core::{Agent, AgentPhase};
use crate::project_workspace::OwnerControl;
use crate::protocol::TreeAction;
use crate::slab::{BranchManifestV1, ExtentDescriptorV1, LineageSnapshot, SpineEntryV1};
use crate::slash::{
    self, LayoutAction, PaneAction, ProjectAction, SessionAction, SlashCommand, WorktreeAction,
};
use crate::synergy::bento::{Direction, LayoutModel, PageViewMode};
use crate::synergy::btw_contract::{BtwReceipt, BtwRequest, BtwStatus};
use crate::synergy::profile::{
    ApprovalLevel, EffectiveProfile, GlobalProfileDefaults, HibernatablePageBuffers,
    PageActivitySnapshot, PageProfileOverride, PageResidency, PageResidencyEvent,
    PageResidencyTransition, ProfileError, ProjectTabProfile,
};
use crate::synergy::tokens::AccentToken;
use crate::tui::app::{MAX_MESSAGE_BYTES, MessageRole, TuiEffect, TuiState};
use crate::tui::bento::BentoSlotRecord;
use crate::tui::chrome::{
    ChromePageProfileBadge, ChromeTabProfileBadge, format_page_override_badge,
    format_tab_profile_pill,
};
use crate::tui::host::{bind_agent_to_active_project, reload_state_from_agent};
use crate::tui::loop_ops::refresh_session_list;
use crate::tui::palette::PaletteProfileEntry;
use crate::tui::theme::StatusTone;
use crate::tui::workspace::{SubTabKind, TuiBtwPaneState, inline_token, truncate_bytes};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashDispatchAction {
    Continue,
    Interrupt,
    Quit,
}

fn format_recovery_card(value: &serde_json::Value) -> String {
    let mut lines = Vec::new();
    if let Some(action) = value.get("action").and_then(serde_json::Value::as_str) {
        lines.push(format!("recovery: {action}"));
    } else {
        lines.push("recovery:".into());
    }
    if let Some(started) = value
        .get("execution_started")
        .and_then(serde_json::Value::as_bool)
    {
        lines.push(format!("  execution_started: {started}"));
    }
    if let Some(ops) = value
        .get("operations")
        .or_else(|| value.get("pending"))
        .and_then(serde_json::Value::as_array)
    {
        if ops.is_empty() {
            lines.push("  (no pending interrupted operations)".into());
        } else {
            for op in ops.iter().take(6) {
                let id = op["operation_id"]
                    .as_str()
                    .or_else(|| op["id"].as_str())
                    .unwrap_or("op");
                let kind = op["kind"].as_str().unwrap_or("operation");
                let turn = op["turn_id"].as_str().unwrap_or("-");
                lines.push(format!("  {id} [{kind}] {turn}"));
            }
        }
    }
    if lines.len() == 1 {
        let card = crate::slash::format::format_view_card("recovery", value);
        if card.starts_with("recovery:") {
            return card;
        }
        return format!("recovery:\n{card}");
    }
    lines.join("\n")
}

fn push_view_card(
    state: &mut TuiState,
    label: &str,
    err_prefix: &str,
    res: Result<serde_json::Value, impl std::fmt::Display>,
) {
    match res {
        Ok(data) => {
            let text = if label == "recovery" {
                format_recovery_card(&data)
            } else {
                let card = crate::slash::format::format_view_card(label, &data);
                let prefix = format!("{label}:");
                if card.starts_with(&prefix) {
                    card
                } else {
                    format!("{prefix}\n{card}")
                }
            };
            state.push_message(MessageRole::System, bounded_display(&text));
        }
        Err(err) => state.push_message(MessageRole::Error, format!("{err_prefix}: {err}")),
    }
}

fn push_ok_err(state: &mut TuiState, ok: bool, ok_msg: String, err_msg: String) {
    state.push_message(
        if ok {
            MessageRole::System
        } else {
            MessageRole::Error
        },
        if ok { ok_msg } else { err_msg },
    );
}

/// Find the coordinator currently holding `request_id` for `project`.
pub(crate) fn coordinator_holding(
    approvals: &BTreeMap<String, OwnerControl>,
    project: &str,
    request_id: &str,
) -> Option<ApprovalCoordinator> {
    approvals
        .values()
        .filter(|c| c.project == project)
        .filter_map(|c| c.approval.as_ref())
        .find(|coord| coord.is_pending(request_id))
        .cloned()
}

/// Answer one pending approval request against the owning [`ApprovalCoordinator`].
pub fn respond_tui_approval(
    state: &mut TuiState,
    coordinator: &ApprovalCoordinator,
    owner_project: Option<&str>,
    identity: (&str, &str, &str, &str),
    choice: (bool, bool),
) -> Result<(), ApprovalError> {
    let (project, request_id, turn_id, call_id) = identity;
    let (allow, remember) = choice;
    if owner_project != Some(project) || state.active_project() != project {
        return Err(ApprovalError::Invalid(
            "Approval belongs to another project".into(),
        ));
    }
    let valid = state.project_approvals.get(project).is_some_and(|reqs| {
        reqs.iter()
            .any(|r| r.request_id == request_id && r.turn_id == turn_id && r.call_id == call_id)
    });
    if !valid || !coordinator.is_pending(request_id) {
        return Err(ApprovalError::UnknownRequest);
    }
    let message = state
        .last_approval_feedback
        .take()
        .filter(|(id, _)| id == request_id)
        .map(|(_, s)| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    coordinator.respond(ApprovalResponse {
        request_id: request_id.into(),
        decision: if allow {
            ApprovalDecision::Allow
        } else {
            ApprovalDecision::Deny
        },
        remember,
        message,
    })?;
    state.retire_approval(request_id);
    state.push_message(
        MessageRole::System,
        format!(
            "Approval decision submitted: {}{}",
            if allow { "allow" } else { "deny" },
            if remember { " · remember" } else { " once" }
        ),
    );
    Ok(())
}

/// Shared typed branch controls. Browse/select never dispatch a provider job.
pub fn dispatch_tree_input(state: &mut TuiState, agent: Option<&mut Agent>, input: &str) -> bool {
    if slash::tree_control(input).is_none() {
        return false;
    }
    let result = if state.is_busy() {
        Err("tree control requires an idle project".into())
    } else if let Some(agent) = agent {
        crate::slash_actions::tree_control_request(
            agent.session().session_id(),
            "tui-tree-control",
            input,
        )
        .and_then(|req| agent.tree_request(req.expect("recognized tree control"), &|| false))
        .map_err(|e| e.to_string())
        .map(|value| {
            if matches!(
                slash::tree_control(input),
                Some(Ok(TreeAction::Select { .. }))
            ) {
                reload_state_from_agent(state, agent);
            }
            state.refresh_session_snapshot(agent.session());
            state.push_message(MessageRole::System, format_tree_projection(&value));
        })
    } else {
        Err("tree control requires an idle owner".into())
    };
    if let Err(err) = result {
        state.push_message(MessageRole::Error, err);
        state.set_rejected_input(input);
    }
    true
}

/// Handle `/reasoning` through the actual Agent setter.
pub fn dispatch_reasoning_input(
    state: &mut TuiState,
    agent: Option<&mut Agent>,
    input: &str,
) -> bool {
    match slash::parse(input) {
        Ok(Some(SlashCommand::Reasoning { level })) => {
            if !apply_reasoning(state, agent, level) {
                state.set_rejected_input(input);
            }
            true
        }
        Err(
            error @ slash::SlashError::UnexpectedArgument {
                command: "reasoning",
            },
        ) => {
            state.push_message(MessageRole::Error, error.to_string());
            state.set_rejected_input(input);
            true
        }
        _ => false,
    }
}

fn apply_reasoning(state: &mut TuiState, agent: Option<&mut Agent>, level: Option<String>) -> bool {
    let result = if state.is_busy() {
        Err("reasoning selection requires an idle project".to_owned())
    } else if let Some(agent) = agent {
        if let Some(effort) = level {
            agent
                .set_reasoning_effort((effort != "default").then_some(effort))
                .map_err(|e| e.to_string())
                .map(|()| {
                    state.refresh_transcript_status(agent);
                    state.push_message(
                        MessageRole::System,
                        format!(
                            "reasoning selected: {}",
                            agent.reasoning_effort().unwrap_or("provider default")
                        ),
                    );
                })
        } else {
            state
                .update_model_catalog(agent)
                .map_err(|e| e.to_string())
                .and_then(|()| {
                    if state.reasoning_choices().is_empty() {
                        Err(
                            "Reasoning selection unavailable: this backend has no model registry"
                                .to_owned(),
                        )
                    } else {
                        state.set_input("/reasoning ");
                        Ok(())
                    }
                })
        }
    } else {
        Err("reasoning selection requires an idle project".to_owned())
    };
    match result {
        Ok(()) => true,
        Err(error) => {
            state.push_message(MessageRole::Error, error);
            false
        }
    }
}

/// Execute the local transport-independent part of an active slash command.
pub fn dispatch_slash_command(
    command: SlashCommand,
    state: &mut TuiState,
    mut agent: Option<&mut Agent>,
) -> SlashDispatchAction {
    match command {
        SlashCommand::Project { action } => {
            dispatch_project_command(state, agent.as_deref_mut(), action)
        }
        SlashCommand::Yolo { enabled } => match agent.as_deref_mut() {
            Some(ag) => {
                let on = enabled.unwrap_or(
                    ag.configured_approval_policy().unwrap_or_default().mode != ApprovalMode::Never,
                );
                let mode = if on {
                    ApprovalMode::Never
                } else {
                    ApprovalMode::ReadOnly
                };
                let mut policy = ag.configured_approval_policy().unwrap_or_default();
                policy.mode = mode;
                ag.set_approval_policy(policy);
                state.set_project_approval_mode(mode);
                state.set_auto_approve(on);
                state.push_message(
                    MessageRole::System,
                    format!("yolo {}", if on { "on" } else { "off" }),
                );
            }
            None => state.push_message(MessageRole::Error, "yolo requires an idle owner"),
        },
        SlashCommand::Approval { mode: None } => match agent.as_deref_mut() {
            Some(ag) => {
                let mode = ag.configured_approval_policy().unwrap_or_default().mode;
                state.push_message(
                    MessageRole::System,
                    format!(
                        "approval mode: {}",
                        crate::headless::approval_mode_label(mode)
                    ),
                );
            }
            None => state.push_message(MessageRole::Error, "approval requires an idle owner"),
        },
        SlashCommand::Approval { mode: Some(mode) } => {
            let mode = mode.to_ascii_lowercase();
            let chosen = match mode.as_str() {
                "ask" => Some(ApprovalMode::ReadOnly),
                "always" => Some(ApprovalMode::Always),
                "never" => Some(ApprovalMode::Never),
                _ => None,
            };
            match (chosen, agent.as_deref_mut()) {
                (None, _) => state.push_message(
                    MessageRole::Error,
                    "approval mode must be ask, always, or never",
                ),
                (Some(chosen), Some(ag)) => {
                    let mut policy = ag.configured_approval_policy().unwrap_or_default();
                    policy.mode = chosen;
                    ag.set_approval_policy(policy);
                    state.set_project_approval_mode(chosen);
                    state.push_message(MessageRole::System, format!("approval mode: {mode}"));
                }
                (Some(_), None) => {
                    state.push_message(MessageRole::Error, "approval requires an idle owner")
                }
            }
        }
        SlashCommand::Reasoning { level } => {
            apply_reasoning(state, agent.as_deref_mut(), level);
        }
        SlashCommand::Help { topic } => {
            let text = if topic.as_deref() == Some("input") {
                Some("Input: Enter sends; Ctrl-J/Shift-Enter newline; Ctrl-W deletes word; Ctrl-R history search; Ctrl-G external editor; Ctrl-B/F6 Navigate/Resize/Copy mode; Ctrl-T Go-to Folder; Alt-P Go-to Navigator; Alt-T Trajectory; Alt-A Approvals; Alt-R Reasoning; Ctrl-O Tool logs; Alt-C Copy reply.".into())
            } else {
                slash::help(topic.as_deref())
            };
            match text {
                Some(h) => state.push_message(MessageRole::System, h),
                None => state.push_message(
                    MessageRole::Error,
                    "unknown help topic; type /help for available commands",
                ),
            }
        }
        SlashCommand::Model { name } => match (name, agent.as_deref_mut()) {
            (Some(name), Some(ag)) => match ag.set_model(Some(name.clone())) {
                Ok(()) => {
                    state.refresh_transcript_status(ag);
                    if let Err(err) = state.update_model_catalog(ag) {
                        state.push_message(
                            MessageRole::Error,
                            format!("model catalog refresh failed: {err}"),
                        );
                    }
                    state.push_message(
                        MessageRole::System,
                        format!("model selected: {}", inline_token(&name, 160)),
                    );
                }
                Err(err) => {
                    state.push_message(MessageRole::Error, format!("model change failed: {err}"))
                }
            },
            (Some(name), None) => state.push_message(
                MessageRole::System,
                format!("model selected: {}", inline_token(&name, 160)),
            ),
            (None, Some(ag)) => match state.update_model_catalog(ag) {
                Ok(()) if !state.model_catalog.entries.is_empty() => state.set_input("/model "),
                Ok(()) => state.push_message(
                    MessageRole::Error,
                    "Model selection unavailable: this backend has no model registry",
                ),
                Err(err) => state.push_message(MessageRole::Error, err.to_string()),
            },
            (None, None) => state.push_message(
                MessageRole::Error,
                "model selection requires an idle project",
            ),
        },
        SlashCommand::Models => match agent.as_deref().map(crate::slash_actions::models_value) {
            Some(res) => push_view_card(state, "models", "models failed", res),
            None => state.push_message(
                MessageRole::Error,
                "model catalogue requires an idle project",
            ),
        },
        SlashCommand::Doctor => push_view_card(
            state,
            "doctor",
            "doctor failed",
            crate::config::doctor_value(None),
        ),
        SlashCommand::Status => {
            let msg = agent
                .as_deref()
                .map(format_agent_status)
                .unwrap_or_else(|| {
                    "status: agent host is busy; no model request was submitted".into()
                });
            state.push_message(MessageRole::System, msg);
        }
        SlashCommand::History { limit } => state.push_message(
            MessageRole::System,
            format_history(agent.as_deref(), state, limit),
        ),
        SlashCommand::Resources { path } => match crate::headless::collect_resource_snapshot_at(
            path.as_deref(),
            &state.project_cwd(),
        ) {
            Ok(snap) => state.push_message(MessageRole::System, format_resource_summary(&snap)),
            Err(err) => state.push_message(
                MessageRole::Error,
                format!("resource collection failed: {err}"),
            ),
        },
        SlashCommand::Layout { action } => dispatch_layout_command(state, action),
        SlashCommand::Pane { action } => dispatch_pane_command(state, action),
        SlashCommand::Dashboard => {
            state.shell.switch_mode(PageViewMode::Dashboard);
            state.set_status("Dashboard");
            state.push_message(MessageRole::System, "switched to Headless Agent Dashboard");
        }
        SlashCommand::Ssh { .. } => {
            let hosts = state.shell.remote_hosts();
            if hosts.is_empty() {
                state.push_message(
                    MessageRole::System,
                    "ssh: no remote hosts connected (use /project open ssh:<host>:<path>)",
                );
            } else {
                let lines: Vec<_> = hosts
                    .iter()
                    .map(|h| {
                        format!(
                            "{} ({}@{}:{}) {:?}",
                            h.alias, h.user, h.host, h.port, h.phase
                        )
                    })
                    .collect();
                state.push_message(
                    MessageRole::System,
                    format!("ssh hosts:\n{}", lines.join("\n")),
                );
            }
        }
        SlashCommand::Clear => {
            state.clear_messages();
            state.set_status("Ready");
        }
        SlashCommand::Trajectory => match agent.as_deref() {
            Some(ag) => match ag.selected_history() {
                Ok(history) => state.open_trajectory_viewer_with_turns(history),
                Err(err) => {
                    state.push_message(MessageRole::Error, format!("trajectory failed: {err}"))
                }
            },
            None => {
                state.open_trajectory_viewer();
                state.push_effect(crate::tui::app::TuiEffect::RefreshTrajectory);
            }
        },
        SlashCommand::Cancel => {
            state.set_status("Interrupt requested");
            return SlashDispatchAction::Interrupt;
        }
        SlashCommand::Exit => return SlashDispatchAction::Quit,
        SlashCommand::Session { action } => {
            dispatch_session_command(state, agent.as_deref_mut(), action)
        }
        SlashCommand::Recovery { action } => match agent.as_deref_mut() {
            Some(ag) => {
                let res = crate::headless::recovery_view(ag, &action);
                if res.is_ok() {
                    state.refresh_session_snapshot(ag.session());
                }
                push_view_card(state, "recovery", "recovery failed", res);
            }
            None => state.push_message(
                MessageRole::Error,
                "recovery requires the idle session owner",
            ),
        },
        SlashCommand::Mailbox { action } => match agent.as_deref_mut() {
            Some(ag) => match crate::headless::mailbox_slash_view(ag, &action) {
                Ok(data) => {
                    let correlated = data["messages"].as_array().is_some_and(|msgs| {
                        msgs.iter().any(|entry| {
                            entry["message"]["payload"]
                                .get("in_reply_to")
                                .and_then(|v| v.as_str())
                                .is_some()
                        })
                    });
                    let header = if correlated {
                        "mailbox (correlated result received)"
                    } else {
                        "mailbox"
                    };
                    let card = crate::slash::format::format_mail_card(&data);
                    state.push_message(
                        MessageRole::System,
                        bounded_display(&format!("{header}:\n{card}")),
                    );
                }
                Err(err) => {
                    state.push_message(MessageRole::Error, format!("mailbox failed: {err}"))
                }
            },
            None => state.push_message(
                MessageRole::Error,
                "mailbox command requires the session owner",
            ),
        },
        SlashCommand::Resume { sequence } => match agent.as_deref_mut() {
            Some(ag) => {
                let res = crate::headless::resume_session_view(ag, sequence);
                if res.is_ok() {
                    if sequence.is_none() {
                        reload_state_from_agent(state, ag);
                    }
                    state.refresh_session_snapshot(ag.session());
                }
                push_view_card(state, "resume", "resume failed", res);
            }
            None => state.push_message(
                MessageRole::Error,
                "session replay is unavailable while the agent is busy",
            ),
        },
        SlashCommand::Compact => match agent.as_deref_mut() {
            Some(ag) => push_view_card(
                state,
                "compact",
                "compact failed",
                crate::headless::compact_context_view(ag),
            ),
            None => state.push_message(
                MessageRole::Error,
                "context compaction is unavailable while the agent is busy",
            ),
        },
        SlashCommand::Diff { path } => {
            let root = state
                .project_metadata(state.active_project())
                .filter(|m| !m.cwd.trim().is_empty())
                .map(|m| PathBuf::from(&m.cwd))
                .or_else(|| {
                    agent
                        .as_deref()
                        .and_then(|a| a.attachment_workspace_root())
                        .map(std::path::Path::to_path_buf)
                });
            match root
                .ok_or_else(|| "diff requires a selected project workspace".to_owned())
                .and_then(|r| {
                    crate::slash_actions::diff_value_at(&r, path.as_deref())
                        .map_err(|e| e.to_string())
                }) {
                Ok(data) => state.push_message(MessageRole::System, format_diff_view(&data)),
                Err(err) => state.push_message(MessageRole::Error, format!("diff failed: {err}")),
            }
        }
        SlashCommand::Attach { path } => match agent.as_deref_mut() {
            Some(ag) => push_view_card(
                state,
                "attachment staged",
                "attachment failed",
                crate::slash_actions::attach_value(ag, &path),
            ),
            None => state.push_message(
                MessageRole::Error,
                "attachment staging is unavailable while the agent is busy",
            ),
        },
        SlashCommand::Approve { id, decision } => match agent {
            Some(ag) => push_view_card(
                state,
                "approval resolved",
                "approval failed",
                crate::headless::respond_to_slash_approval(ag, &id, decision),
            ),
            None => state.push_message(
                MessageRole::Error,
                "approval response is unavailable while the agent is busy",
            ),
        },
        SlashCommand::Worktree { action } => dispatch_worktree_command(state, action),
    }
    if !state.is_busy() {
        state.set_status("Ready");
    }
    SlashDispatchAction::Continue
}

fn dispatch_project_command(
    state: &mut TuiState,
    mut agent: Option<&mut Agent>,
    action: ProjectAction,
) {
    match action {
        ProjectAction::List => state.push_message(
            MessageRole::System,
            format!(
                "projects: {} (active: {})\n{}",
                state.project_tabs().join(", "),
                state.active_project(),
                TuiState::project_navigation_model()
            ),
        ),
        ProjectAction::Open { name } => {
            if crate::synergy::RemoteWorkspaceSpec::looks_remote(&name)
                && let Ok(spec) = crate::synergy::RemoteWorkspaceSpec::parse(&name)
            {
                let ok = state.open_project_tab(name.clone());
                if ok && let Some(idx) = state.project_index(&name) {
                    let key = state.project_tabs()[idx].clone();
                    state
                        .workspace
                        .project_metadata
                        .entry(key)
                        .or_default()
                        .source = Some(format!("ssh:{}", spec.display()));
                }
                push_ok_err(
                    state,
                    ok,
                    format!("remote project: {}", spec.display()),
                    format!("project already exists: {name}"),
                );
            } else {
                let ok = state.open_project_tab(name.clone());
                if ok && let Some(ag) = agent.as_deref_mut() {
                    bind_agent_to_active_project(state, ag);
                }
                push_ok_err(
                    state,
                    ok,
                    format!("project opened: {name}"),
                    format!("project already exists or has an invalid name: {name}"),
                );
            }
        }
        ProjectAction::Select { name } => {
            let ok = state
                .project_index(&name)
                .is_some_and(|i| state.select_project_tab(i));
            if ok && let Some(ag) = agent.as_deref_mut() {
                bind_agent_to_active_project(state, ag);
            }
            push_ok_err(
                state,
                ok,
                format!("project selected: {name}"),
                format!("project not found: {name}"),
            );
        }
        ProjectAction::Close { name } => {
            if name == state.active_project()
                && agent
                    .as_ref()
                    .is_some_and(|a| a.phase() == AgentPhase::Running)
            {
                state.push_message(
                    MessageRole::Error,
                    "Project has running work; wait or cancel it before closing.",
                );
                return;
            }
            let was_active = state.active_project() == name;
            let ok = state.close_project_tab(&name);
            if ok
                && was_active
                && let Some(ag) = agent
            {
                bind_agent_to_active_project(state, ag);
            }
            push_ok_err(
                state,
                ok,
                format!("project closed: {name}"),
                format!("cannot close project: {name}"),
            );
        }
        ProjectAction::Move { name, index } => {
            let ok = state.move_project_tab(&name, index);
            push_ok_err(
                state,
                ok,
                format!("project moved: {name} -> {index}"),
                format!("cannot move project: {name}"),
            );
        }
        ProjectAction::Rename { old, new } => {
            let ok = state.rename_project_tab(&old, new.clone());
            push_ok_err(
                state,
                ok,
                format!("project renamed: {old} -> {new}"),
                format!("cannot rename project: {old}"),
            );
        }
        ProjectAction::Style { name, style } => {
            let ok = state.style_project_tab(&name, &style);
            push_ok_err(
                state,
                ok,
                format!("project style: {name} = {style}"),
                format!("unknown project or style: {name}/{style}"),
            );
        }
    }
}

fn dispatch_session_command(
    state: &mut TuiState,
    mut agent: Option<&mut Agent>,
    action: SessionAction,
) {
    match action {
        SessionAction::New => state.push_message(
            MessageRole::Error,
            "new session requires the asynchronous durable project owner",
        ),
        SessionAction::List => {
            if let Some(owner) = agent.as_deref() {
                refresh_session_list(state, owner.session());
            }
            push_view_card(
                state,
                "sessions",
                "session listing failed",
                crate::headless::session_lifecycle_view(
                    &SessionAction::List,
                    agent.as_deref().map(|a| a.session().path()),
                ),
            );
        }
        SessionAction::Search { query } => {
            let res = agent
                .as_deref()
                .and_then(|a| a.session().path().parent())
                .ok_or_else(|| "session search requires an active session owner".to_owned())
                .and_then(|dir| crate::headless::session_search_view_in(dir, &query));
            push_view_card(state, "session search", "session search failed", res);
        }
        SessionAction::Open { path } => match agent.as_deref_mut() {
            Some(ag) => {
                let res = crate::headless::open_session_path(ag, &path);
                if res.is_ok() {
                    reload_state_from_agent(state, ag);
                }
                push_view_card(state, "session opened", "session open failed", res);
            }
            None => state.push_message(
                MessageRole::Error,
                "session cannot be opened while the agent is busy",
            ),
        },
        SessionAction::ResumeLast => match agent.as_deref_mut() {
            Some(ag) => {
                let res = crate::headless::resume_last_session_view(ag);
                if res.is_ok() {
                    reload_state_from_agent(state, ag);
                }
                push_view_card(state, "session resumed", "session resume-last failed", res);
            }
            None => state.push_message(
                MessageRole::Error,
                "session resume-last requires the session owner",
            ),
        },
        SessionAction::Gc { policy } => match agent.as_deref() {
            Some(ag) => push_view_card(
                state,
                "session gc",
                "session gc failed",
                crate::headless::session_gc_view(ag, &policy),
            ),
            None => state.push_message(
                MessageRole::Error,
                "session gc is unavailable while the agent is busy",
            ),
        },
        other => {
            let label = match &other {
                SessionAction::Fork { .. } => "session fork",
                SessionAction::Export { .. } => "session export",
                SessionAction::Import { .. } => "session import",
                SessionAction::RetireMailbox { .. } => "session retire-mailbox",
                _ => "session",
            };
            push_view_card(
                state,
                label,
                "session failed",
                crate::headless::session_lifecycle_view(
                    &other,
                    agent.as_deref().map(|a| a.session().path()),
                ),
            );
        }
    }
}

fn dispatch_worktree_command(state: &mut TuiState, action: WorktreeAction) {
    let msg = match action {
        WorktreeAction::List => {
            let active = state.active_subtab();
            state
                .subtabs()
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let kind = match t.kind {
                        SubTabKind::Main => "main",
                        SubTabKind::Worktree => "worktree",
                        SubTabKind::InPlace => "in-place",
                    };
                    format!(
                        "{}{} [{kind}] {}",
                        if i == active { "*" } else { " " },
                        t.name,
                        t.root
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        WorktreeAction::Add {
            in_place: true,
            name,
        } => {
            if state.subtab_add_in_place(name) {
                "layer-2 tab added (in place)".into()
            } else {
                "cannot add layer-2 tab".into()
            }
        }
        WorktreeAction::Add {
            in_place: false,
            name,
        } => match state.subtab_add_worktree(name) {
            Ok(label) => format!("worktree sub-tab added: {label}"),
            Err(err) => format!("worktree add failed: {err}"),
        },
        WorktreeAction::Select { index } => {
            if state.subtab_select(index) {
                format!("sub-tab selected: {index}")
            } else {
                format!("no such sub-tab: {index}")
            }
        }
        WorktreeAction::Close { index } => {
            if state.subtab_close(index) {
                format!("sub-tab closed: {index}")
            } else {
                format!("cannot close sub-tab: {index}: {}", state.status())
            }
        }
        WorktreeAction::Move { index, target } => {
            if state.subtab_move(index, target) {
                format!("sub-tab moved: {index} -> {target}")
            } else {
                format!("cannot move sub-tab: {index}")
            }
        }
        WorktreeAction::Rename { index, name } => {
            if state.subtab_rename(index, &name) {
                format!("sub-tab renamed: {index} -> {name}")
            } else {
                format!("cannot rename sub-tab: {index}")
            }
        }
        WorktreeAction::Concurrency { index, delta } => {
            if state.subtab_concurrency(index, delta as isize) {
                format!("sub-tab concurrency updated: {index} {delta:+}")
            } else {
                format!("cannot update concurrency: {index}")
            }
        }
    };
    state.push_message(MessageRole::System, msg);
}

fn dispatch_layout_command(state: &mut TuiState, action: LayoutAction) {
    match action {
        LayoutAction::Show { tab } => {
            let target = tab.unwrap_or_else(|| state.workspace_tab());
            let summary = if target == state.workspace_tab() {
                state.workspace_layout_summary()
            } else {
                let model = LayoutModel::new(target);
                let (w, h) = state.workspace_viewport();
                let snap = model.compute(w, h);
                serde_json::json!({ "tab": model.tab, "breakpoint": snap.breakpoint, "visible_panes": snap.visible_panes().map(|p| p.id).collect::<Vec<_>>() })
            };
            state.push_message(
                MessageRole::System,
                format!("layout show:\n{}", bounded_display(&summary.to_string())),
            );
        }
        LayoutAction::Preset { tab } | LayoutAction::Reset { tab } => {
            let is_preset = matches!(action, LayoutAction::Preset { .. });
            let target = tab.unwrap_or_else(|| state.workspace_tab());
            state.set_workspace_tab(target);
            state.reset_workspace_layout();
            state.push_message(
                MessageRole::System,
                format!(
                    "{}: {target}",
                    if is_preset {
                        "layout preset applied"
                    } else {
                        "layout reset"
                    }
                ),
            );
        }
        LayoutAction::Save => {
            state.request_layout_save();
            state.push_message(
                MessageRole::System,
                "layout save requested; preferences will be written at the next checkpoint",
            );
        }
    }
}

fn dispatch_pane_command(state: &mut TuiState, action: PaneAction) {
    match action {
        PaneAction::Show => state.push_message(
            MessageRole::System,
            format!(
                "pane state:\n{}",
                bounded_display(&state.workspace_layout_summary().to_string())
            ),
        ),
        PaneAction::Focus { pane } => {
            let ok = state.focus_workspace_pane(pane);
            push_ok_err(
                state,
                ok,
                format!("pane focused: {pane}"),
                format!("pane unavailable in the active tab: {pane}"),
            );
        }
        PaneAction::Collapse { pane } => {
            let ok = state.set_workspace_pane_collapsed(pane, true);
            push_ok_err(
                state,
                ok,
                format!("pane collapsed: {pane}"),
                format!("pane unavailable in the active tab: {pane}"),
            );
        }
        PaneAction::Expand { pane } => {
            let ok = state.set_workspace_pane_collapsed(pane, false);
            push_ok_err(
                state,
                ok,
                format!("pane expanded: {pane}"),
                format!("pane unavailable in the active tab: {pane}"),
            );
        }
        PaneAction::Toggle { pane } => match state.toggle_workspace_pane(pane) {
            Some(c) => state.push_message(
                MessageRole::System,
                format!("pane {}: {pane}", if c { "collapsed" } else { "expanded" }),
            ),
            None => state.push_message(
                MessageRole::Error,
                format!("pane unavailable in the active tab: {pane}"),
            ),
        },
    }
}

pub(crate) fn format_tree_projection(value: &serde_json::Value) -> String {
    let page = value.get("tree").unwrap_or(value);
    let mut lines = vec![format!(
        "Tree · {} entries",
        page["total"].as_u64().unwrap_or(0)
    )];
    for node in page["nodes"].as_array().into_iter().flatten() {
        lines.push(format!(
            "{} · {}",
            node["entry"]["role"].as_str().unwrap_or("entry"),
            node["annotation"]["name"].as_str().unwrap_or("")
        ));
        lines.push(node["entry"]["id"].as_str().unwrap_or("").to_owned());
    }
    lines.push("Active leaf:".into());
    lines.push(
        value
            .get("active_leaf")
            .unwrap_or(&page["active_leaf"])
            .as_str()
            .unwrap_or("root")
            .into(),
    );
    lines.join("\n")
}

pub(crate) fn format_output_projection(value: &serde_json::Value) -> String {
    value["text"].as_str().map_or_else(
        || format!("Output cleanup removed {} artifact(s)", value["removed"]),
        |text| {
            format!(
                "Output {} · {} bytes {}..{}\n\n```text\n{text}\n```",
                value["artifact_id"].as_str().unwrap_or(""),
                value["stream"].as_str().unwrap_or(""),
                value["raw_start"],
                value["raw_end"]
            )
        },
    )
}

pub(crate) fn format_resource_view(value: &serde_json::Value) -> String {
    if !value["resources"].is_object() {
        return bounded_display(&serde_json::to_string_pretty(value).unwrap_or_default());
    }
    let mut text = String::from("Resource sources (full paths):\n");
    for kind in ["skills", "templates"] {
        for entry in value["resources"][kind]
            .as_array()
            .into_iter()
            .flatten()
            .take(16)
        {
            if let Some(source) = entry["source"].as_str() {
                text.push_str(&format!(
                    "{kind}: {} · {}\n",
                    serde_json::to_string(source).unwrap_or_default(),
                    entry["source_hash"].as_str().unwrap_or("")
                ));
            }
        }
    }
    text.push('\n');
    text.push_str(&serde_json::to_string_pretty(value).unwrap_or_default());
    if text.len() > MAX_MESSAGE_BYTES {
        const NOTICE: &str = "\n[resource detail truncated; source index above]";
        text.truncate(truncate_bytes(&text, MAX_MESSAGE_BYTES - NOTICE.len()).len());
        text.push_str(NOTICE);
    }
    text
}

pub(crate) fn bounded_display(value: &str) -> String {
    inline_token(value, 512)
}

fn format_agent_status(agent: &Agent) -> String {
    let snap = agent.snapshot();
    format!(
        "phase={:?} backend={} model={} active_turn={} session_turns={}",
        snap.phase,
        inline_token(&snap.backend, 96),
        snap.model
            .as_deref()
            .map(|v| inline_token(v, 160))
            .unwrap_or_else(|| "<provider default>".into()),
        snap.active_turn_id
            .as_deref()
            .map(|v| inline_token(v, 96))
            .unwrap_or_else(|| "<none>".into()),
        snap.session.turn_count,
    )
}

fn format_history(agent: Option<&Agent>, state: &TuiState, limit: Option<usize>) -> String {
    let limit = limit.unwrap_or(20).clamp(1, 128);
    if let Some(ag) = agent {
        let turns = match ag.selected_history() {
            Ok(t) => t,
            Err(err) => return format!("history unavailable: {err}"),
        };
        if turns.is_empty() {
            return "history: empty".into();
        }
        let start = turns.len().saturating_sub(limit);
        return turns[start..]
            .iter()
            .map(|t| {
                format!(
                    "{} {}: {}",
                    inline_token(&t.id, 96),
                    format!("{:?}", t.role).to_ascii_lowercase(),
                    bounded_display(&t.content)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    let msgs: Vec<_> = state
        .transcript
        .messages()
        .iter()
        .rev()
        .map(|m| &m.msg)
        .take(limit)
        .collect();
    if msgs.is_empty() {
        "history: empty".into()
    } else {
        msgs.into_iter()
            .rev()
            .map(|m| format!("{}: {}", m.role.label(), bounded_display(&m.text)))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn format_diff_view(value: &serde_json::Value) -> String {
    let (path, changed, truncated) = (
        value["path"].as_str().unwrap_or("."),
        value["changed"].as_bool().unwrap_or(false),
        value["truncated"].as_bool().unwrap_or(false),
    );
    let mut rendered = format!(
        "diff {} changed={changed} truncated={truncated}",
        bounded_display(path)
    );
    if let Some(s) = value["status"].as_str().filter(|s| !s.is_empty()) {
        rendered.push_str("\nstatus: ");
        rendered.push_str(s);
    }
    if let Some(d) = value["diff"].as_str().filter(|d| !d.is_empty()) {
        rendered.push('\n');
        rendered.push_str(d);
    }
    rendered
}

fn format_resource_summary(snap: &crate::resources::ResourceSnapshot) -> String {
    format!(
        "resources: files={} dirs={} bytes={} truncated={} processes={}",
        snap.workspace.files,
        snap.workspace.directories,
        snap.workspace.bytes,
        snap.workspace.truncated,
        snap.processes.total
    )
}

// ============================================================================
// ZPT-014: L1 Tab / L2 Page Profile Switcher, 3-State PageResidency & /btw UX
// ============================================================================

/// Parsed `/profile` slash command (`ZPT-014`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileSlashCommand {
    Show,
    Tab {
        name: String,
        explicit_confirm: bool,
    },
    Page {
        name: String,
        explicit_confirm: bool,
    },
    PageInherit,
}

/// Parsed `/btw` or `/copy btw` slash command (`ZPT-014`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BtwSlashCommand {
    Ask { question: String },
    Cancel,
    Copy,
}

/// Parse `/profile [show | tab <name> [--confirm] | page <name|inherit> [--confirm]]`.
pub fn parse_profile_command(input: &str) -> Option<Result<ProfileSlashCommand, String>> {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    let head = parts.first()?.trim_start_matches('/').to_ascii_lowercase();
    if head != "profile" {
        return None;
    }
    let args = &parts[1..];
    if args.is_empty() || args[0].eq_ignore_ascii_case("show") {
        return Some(Ok(ProfileSlashCommand::Show));
    }
    let scope = args[0].to_ascii_lowercase();
    let rest = &args[1..];
    let explicit_confirm = rest
        .iter()
        .any(|t| *t == "--confirm" || *t == "--yes" || *t == "confirm");
    let target = rest
        .iter()
        .copied()
        .find(|t| !matches!(*t, "--confirm" | "--yes" | "confirm"));
    match (scope.as_str(), target) {
        ("tab", Some(name)) => Some(Ok(ProfileSlashCommand::Tab {
            name: name.to_owned(),
            explicit_confirm,
        })),
        ("page", Some(name)) if name.eq_ignore_ascii_case("inherit") => {
            Some(Ok(ProfileSlashCommand::PageInherit))
        }
        ("page", Some(name)) => Some(Ok(ProfileSlashCommand::Page {
            name: name.to_owned(),
            explicit_confirm,
        })),
        _ => Some(Err(
            "usage: /profile [show | tab <name> [--confirm] | page <name|inherit> [--confirm]]"
                .into(),
        )),
    }
}

/// Parse `/btw <question>`, `/btw cancel`, or `/copy btw`.
pub fn parse_btw_command(input: &str) -> Option<Result<BtwSlashCommand, String>> {
    let trimmed = input.trim();
    let rest_btw = trimmed
        .strip_prefix("/btw")
        .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace));
    if let Some(rest) = rest_btw {
        let q = rest.trim();
        if q.is_empty() {
            return Some(Err("usage: /btw <question> | /btw cancel".into()));
        }
        if q.eq_ignore_ascii_case("cancel") {
            return Some(Ok(BtwSlashCommand::Cancel));
        }
        return Some(Ok(BtwSlashCommand::Ask {
            question: q.to_owned(),
        }));
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.len() == 2
        && parts[0].eq_ignore_ascii_case("/copy")
        && parts[1].eq_ignore_ascii_case("btw")
    {
        return Some(Ok(BtwSlashCommand::Copy));
    }
    None
}

/// Dispatch `/profile tab <name>` and `/profile page <name|inherit>` updating live
/// `EffectiveProfile`, enforcing non-escalation without explicit confirmation,
/// and syncing L1/L2 chrome badges.
pub fn dispatch_profile_input(
    state: &mut TuiState,
    agent: Option<&mut Agent>,
    input: &str,
) -> bool {
    let Some(parsed) = parse_profile_command(input) else {
        return false;
    };
    match parsed {
        Err(err) => state.push_message(MessageRole::Error, err),
        Ok(ProfileSlashCommand::Show) => {
            let eff = state.active_effective_profile();
            let pill = format_tab_profile_pill(&eff, true).unwrap_or_else(|| "default".into());
            let res = state.page_residency(state.active_project(), state.active_subtab());
            state.push_message(
                MessageRole::System,
                format!(
                    "profile: {pill} · approval={} · accent={} · residency={res:?}",
                    eff.approval_mode.as_str(),
                    eff.accent.name()
                ),
            );
        }
        Ok(ProfileSlashCommand::Tab {
            name,
            explicit_confirm,
        }) => match state.apply_tab_profile_by_name(&name, explicit_confirm) {
            Ok(eff) => {
                if let Some(ag) = agent {
                    let mut policy = ag.configured_approval_policy().unwrap_or_default();
                    policy.mode = eff.approval_mode.to_approval_mode();
                    ag.set_approval_policy(policy);
                }
                let clamp_note = if eff.approval_clamped {
                    " (approval clamped; pass --confirm to widen)"
                } else {
                    ""
                };
                state.push_message(
                    MessageRole::System,
                    format!(
                        "tab profile: {name} · approval={}{clamp_note}",
                        eff.approval_mode.as_str()
                    ),
                );
            }
            Err(err) => state.push_message(MessageRole::Error, err),
        },
        Ok(ProfileSlashCommand::PageInherit) => {
            match state.apply_page_profile_by_name("inherit", false) {
                Ok(eff) => state.push_message(
                    MessageRole::System,
                    format!(
                        "page profile: inherit ({} · approval={})",
                        format_tab_profile_pill(&eff, true).unwrap_or_else(|| "default".into()),
                        eff.approval_mode.as_str()
                    ),
                ),
                Err(err) => state.push_message(MessageRole::Error, err),
            }
        }
        Ok(ProfileSlashCommand::Page {
            name,
            explicit_confirm,
        }) => match state.apply_page_profile_by_name(&name, explicit_confirm) {
            Ok(eff) => {
                let clamp_note = if eff.approval_clamped {
                    " (approval clamped to tab ceiling; pass --confirm to widen)"
                } else {
                    ""
                };
                state.push_message(
                    MessageRole::System,
                    format!(
                        "page profile: {name} · approval={}{clamp_note}",
                        eff.approval_mode.as_str()
                    ),
                );
            }
            Err(err) => state.push_message(MessageRole::Error, err),
        },
    }
    true
}

/// Dispatch `/btw <question>`, `/btw cancel`, and `/copy btw` in `--mode tui`,
/// opening an instant right-hand Bento split sharing parent `Arc<LineageSnapshot>`.
pub fn dispatch_btw_input(state: &mut TuiState, agent: Option<&mut Agent>, input: &str) -> bool {
    let Some(parsed) = parse_btw_command(input) else {
        return false;
    };
    match parsed {
        Err(err) => state.push_message(MessageRole::Error, err),
        Ok(BtwSlashCommand::Cancel) => {
            if state.cancel_tui_btw() {
                state.push_message(MessageRole::System, "btw cancelled");
            } else {
                state.push_message(MessageRole::System, "no active /btw side-pane");
            }
        }
        Ok(BtwSlashCommand::Copy) => match state.copy_last_btw() {
            Some(answer) => {
                state.push_effect(TuiEffect::CopyText(answer));
                state.push_message(MessageRole::System, "copied /btw answer");
            }
            None => state.push_message(MessageRole::Error, "no /btw answer available to copy"),
        },
        Ok(BtwSlashCommand::Ask { question }) => {
            let (session_id, prefix, spine, fallback_summary) = match agent {
                Some(ag) => {
                    let sid = ag.session().session_id().to_owned();
                    let (snap, sp) = ag
                        .session()
                        .lineage_snapshot()
                        .unwrap_or_else(empty_lineage_snapshot);
                    let turns = ag.history().len();
                    (sid, snap, sp, format!("{turns} turns in parent session"))
                }
                None => {
                    let (snap, sp) = empty_lineage_snapshot();
                    (
                        format!("tui-{}", state.active_project()),
                        snap,
                        sp,
                        format!("{} messages in chat", state.message_count()),
                    )
                }
            };
            let runner: BtwRunnerFn = Arc::new(move |req, snap, sp, _agent, cancelled, _emit| {
                if cancelled() {
                    return Err("cancelled".into());
                }
                let latest = sp
                    .last()
                    .and_then(|e| snap.frame_view(e).ok())
                    .map(|v| v.content_utf8().chars().take(120).collect::<String>())
                    .unwrap_or_else(|| fallback_summary.clone());
                Ok(format!(
                    "[read-only /btw] {} (context: {}, extents={})",
                    req.question,
                    latest,
                    snap.extent_count()
                ))
            });
            match state.launch_tui_btw(question, session_id, prefix, spine, runner) {
                Ok(handle) => {
                    let receipt = handle.join();
                    state.apply_btw_receipt(&receipt);
                }
                Err(err) => state.push_message(MessageRole::Error, err),
            }
        }
    }
    true
}

/// Unified v6 slash dispatcher handling `/profile`, `/btw`, and `/copy btw`.
pub fn dispatch_v6_slash_input(
    state: &mut TuiState,
    agent: Option<&mut Agent>,
    input: &str,
) -> bool {
    if parse_profile_command(input).is_some() {
        return dispatch_profile_input(state, agent, input);
    }
    if parse_btw_command(input).is_some() {
        return dispatch_btw_input(state, agent, input);
    }
    false
}

fn empty_lineage_snapshot() -> (Arc<LineageSnapshot>, Arc<[SpineEntryV1]>) {
    let manifest =
        BranchManifestV1::new(&[ExtentDescriptorV1::default()]).expect("default branch manifest");
    (
        Arc::new(LineageSnapshot {
            manifest,
            extents: Vec::new(),
        }),
        Arc::from(Vec::<SpineEntryV1>::new()),
    )
}

fn builtin_named_profile(name: &str) -> ProjectTabProfile {
    let low = name.trim().to_ascii_lowercase();
    match low.as_str() {
        "codex" | "codex-xhigh" => ProjectTabProfile {
            provider_profile: Some("codex".into()),
            model: Some("gpt-5.4".into()),
            reasoning_effort: Some("xhigh".into()),
            approval_mode: Some(ApprovalLevel::ReadOnly),
            accent: Some(AccentToken::Cobalt),
            ..ProjectTabProfile::default()
        },
        "flash" => ProjectTabProfile {
            provider_profile: Some("flash".into()),
            model: Some("gemini-2.5-flash".into()),
            approval_mode: Some(ApprovalLevel::ReadOnly),
            accent: Some(AccentToken::Amber),
            ..ProjectTabProfile::default()
        },
        "readonly" | "read_only" => ProjectTabProfile {
            provider_profile: Some("readonly".into()),
            approval_mode: Some(ApprovalLevel::ReadOnly),
            accent: Some(AccentToken::Sage),
            ..ProjectTabProfile::default()
        },
        "workspace" | "workspace-write" | "workspace_write" => ProjectTabProfile {
            provider_profile: Some("workspace".into()),
            approval_mode: Some(ApprovalLevel::WorkspaceWrite),
            accent: Some(AccentToken::Teal),
            ..ProjectTabProfile::default()
        },
        "full" | "full-access" | "full_access" => ProjectTabProfile {
            provider_profile: Some("full".into()),
            approval_mode: Some(ApprovalLevel::FullAccess),
            accent: Some(AccentToken::Coral),
            ..ProjectTabProfile::default()
        },
        _ => ProjectTabProfile {
            provider_profile: Some(name.trim().to_owned()),
            ..ProjectTabProfile::default()
        },
    }
}

impl TuiState {
    pub fn set_global_profile(&mut self, global: GlobalProfileDefaults) {
        self.workspace.global_profile = global;
        self.sync_profile_chrome();
    }

    pub fn register_named_profile(
        &mut self,
        name: impl Into<String>,
        profile: ProjectTabProfile,
    ) -> Result<(), ProfileError> {
        profile.validate()?;
        self.workspace.named_profiles.insert(name.into(), profile);
        self.sync_profile_chrome();
        Ok(())
    }

    pub fn set_tab_profile(
        &mut self,
        project: &str,
        profile: ProjectTabProfile,
    ) -> Result<EffectiveProfile, ProfileError> {
        profile.validate()?;
        self.workspace
            .tab_profiles
            .insert(project.to_owned(), profile);
        let idx = self.workspace.active_subtab_index(project);
        let eff = self.effective_profile_for(project, idx);
        if let Some(meta) = self.workspace.project_metadata.get_mut(project) {
            meta.approval_mode = eff.approval_mode.to_approval_mode();
        }
        self.sync_profile_chrome();
        Ok(eff)
    }

    fn resolve_named_profile(&self, name: &str) -> ProjectTabProfile {
        self.workspace
            .named_profiles
            .get(name)
            .cloned()
            .unwrap_or_else(|| builtin_named_profile(name))
    }

    /// Switch the active L1 Tab profile by name, enforcing fail-closed approval
    /// non-escalation when widening without `explicit_confirm`.
    pub fn apply_tab_profile_by_name(
        &mut self,
        name: &str,
        explicit_confirm: bool,
    ) -> Result<EffectiveProfile, String> {
        let proj = self.active_project().to_owned();
        let current_level = self.active_effective_profile().approval_mode;
        let mut next = self.resolve_named_profile(name);
        next.validate().map_err(|e| e.to_string())?;
        let mut clamped = false;
        if let Some(req_level) = next.approval_mode
            && !explicit_confirm
            && req_level.rank() > current_level.rank()
        {
            next.approval_mode = Some(current_level);
            clamped = true;
        }
        self.workspace.tab_profiles.insert(proj.clone(), next);
        let page_idx = self.active_subtab();
        let mut eff = self.effective_profile_for(&proj, page_idx);
        eff.approval_clamped |= clamped;
        if let Some(meta) = self.workspace.project_metadata.get_mut(&proj) {
            meta.approval_mode = eff.approval_mode.to_approval_mode();
        }
        self.sync_profile_chrome();
        Ok(eff)
    }

    /// Override (or inherit) the active L2 Page profile by name, enforcing
    /// `ProfileCascadeV1` non-escalation when `explicit_confirm == false`.
    pub fn apply_page_profile_by_name(
        &mut self,
        target: &str,
        explicit_confirm: bool,
    ) -> Result<EffectiveProfile, String> {
        let proj = self.active_project().to_owned();
        let mut st = self.workspace.ensure_subtabs(&proj);
        let active_id = st.active_id.clone();
        let tab_prof = self.workspace.tab_profiles.get(&proj);
        if target.eq_ignore_ascii_case("inherit") {
            st = st.set_profile_override(&active_id, None)?;
            self.workspace
                .confirmed_pages
                .remove(&(proj.clone(), active_id));
            self.workspace.set_host_subtabs(&proj, st);
            self.sync_profile_chrome();
            return Ok(self.active_effective_profile());
        }
        let chosen = self.resolve_named_profile(target);
        let candidate = PageProfileOverride {
            provider_profile: chosen.provider_profile,
            model: chosen.model,
            reasoning_effort: chosen.reasoning_effort,
            approval_mode: chosen.approval_mode,
            tools_policy: chosen.tools_policy,
            memory_tier: chosen.default_memory_tier,
            ..PageProfileOverride::default()
        };
        let eff = EffectiveProfile::resolve(
            &self.workspace.global_profile,
            tab_prof,
            Some(&candidate),
            explicit_confirm,
        )
        .map_err(|e| e.to_string())?;
        let mut stored = candidate;
        stored.approval_mode = if eff.approval_clamped {
            None
        } else {
            Some(eff.approval_mode)
        };
        if eff.explicit_confirm_used {
            self.workspace
                .confirmed_pages
                .insert((proj.clone(), active_id.clone()));
        } else {
            self.workspace
                .confirmed_pages
                .remove(&(proj.clone(), active_id.clone()));
        }
        st = st.set_profile_override(&active_id, Some(stored))?;
        self.workspace.set_host_subtabs(&proj, st);
        self.sync_profile_chrome();
        Ok(eff)
    }

    pub fn effective_profile_for(&self, project: &str, page_idx: usize) -> EffectiveProfile {
        let tab = self.workspace.tab_profiles.get(project);
        let sub = self
            .workspace
            .host_subtabs
            .get(project)
            .and_then(|st| st.tabs.get(page_idx));
        let page = sub.and_then(|t| t.profile_override.as_ref());
        let confirmed = sub.is_some_and(|t| {
            self.workspace
                .confirmed_pages
                .contains(&(project.to_owned(), t.id.clone()))
        });
        EffectiveProfile::resolve(&self.workspace.global_profile, tab, page, confirmed)
            .unwrap_or_else(|_| {
                EffectiveProfile::resolve(&GlobalProfileDefaults::default(), None, None, false)
                    .expect("default global profile always resolves")
            })
    }

    pub fn active_effective_profile(&self) -> EffectiveProfile {
        self.effective_profile_for(self.active_project(), self.active_subtab())
    }

    pub fn page_residency(&self, project: &str, page_idx: usize) -> PageResidency {
        self.workspace
            .host_subtabs
            .get(project)
            .and_then(|st| st.tabs.get(page_idx))
            .and_then(|t| t.residency)
            .unwrap_or(PageResidency::Active)
    }

    pub fn page_buffers_mut(
        &mut self,
        project: &str,
        page_id: &str,
    ) -> &mut HibernatablePageBuffers {
        self.workspace
            .page_buffers
            .entry((project.to_owned(), page_id.to_owned()))
            .or_default()
    }

    fn current_page_activity(
        &self,
        project: &str,
        page_id: &str,
        page_idx: usize,
    ) -> PageActivitySnapshot {
        let eff = self.effective_profile_for(project, page_idx);
        let pinned_btw = usize::from(
            self.workspace
                .active_btw
                .get(&(project.to_owned(), page_id.to_owned()))
                .is_some_and(|b| {
                    b.pinned || matches!(b.status, BtwStatus::Queued | BtwStatus::Streaming)
                }),
        );
        let pending_approvals = self.project_approvals.get(project).map_or(0, Vec::len);
        PageActivitySnapshot {
            phase_idle: !self.busy && self.streaming_job_id.is_none(),
            is_streaming: self.streaming_job_id.is_some(),
            pending_approvals,
            pinned_btw,
            memory_tier: eff.memory_tier,
        }
    }

    fn apply_page_residency_event(
        &mut self,
        project: &str,
        page_idx: usize,
        event: PageResidencyEvent,
    ) -> Option<PageResidencyTransition> {
        let st = self.workspace.ensure_subtabs(project);
        let page_id = st.tabs.get(page_idx)?.id.clone();
        let (next_st, tr) = st.transition_residency(&page_id, event).ok()?;
        self.workspace.set_host_subtabs(project, next_st);
        let buf = self.page_buffers_mut(project, &page_id);
        let _ = buf.apply(event);
        if tr.drop_render_caches {
            buf.active_stream_scratch.clear();
            buf.active_stream_scratch.shrink_to(0);
        }
        Some(tr)
    }

    /// Switch L2 Page within the active project, applying 3-state `PageResidency`:
    /// active streaming/approval/pinned `/btw` -> `BusyBackground` (never drops state);
    /// quiescent pages -> `Hibernated` (`shrink_to(0)` render caches).
    pub fn switch_page_with_residency(
        &mut self,
        next_index: usize,
    ) -> Option<PageResidencyTransition> {
        let proj = self.active_project().to_owned();
        let st = self.workspace.ensure_subtabs(&proj);
        if next_index >= st.tabs.len() {
            return None;
        }
        let cur_idx = self.active_subtab();
        if cur_idx == next_index {
            return None;
        }
        let cur_id = st.tabs[cur_idx].id.clone();
        let next_id = st.tabs[next_index].id.clone();
        let act = self.current_page_activity(&proj, &cur_id, cur_idx);
        let tr = self.apply_page_residency_event(&proj, cur_idx, PageResidencyEvent::Blur(act))?;
        // Select incoming subtab directly without blocking hot wake on synchronous `git status`.
        let st_after_blur = self.workspace.ensure_subtabs(&proj);
        if let Ok(selected) = st_after_blur.select(&next_id) {
            self.workspace.set_host_subtabs(&proj, selected);
        }
        let _ = self.apply_page_residency_event(&proj, next_index, PageResidencyEvent::Focus);
        self.workspace.checkpoint_dirty = true;
        self.sync_profile_chrome();
        Some(tr)
    }

    /// Switch L1 Project Tab applying 3-state `PageResidency` to the departing
    /// tab's active page and waking the incoming tab's active page.
    pub fn switch_tab_with_residency(
        &mut self,
        next_tab: usize,
    ) -> Option<PageResidencyTransition> {
        if next_tab >= self.project_tab_count() || next_tab == self.active_project_index() {
            return None;
        }
        let prev_proj = self.active_project().to_owned();
        let prev_st = self.workspace.ensure_subtabs(&prev_proj);
        let prev_idx = self.active_subtab();
        let prev_id = prev_st.tabs[prev_idx].id.clone();
        let act = self.current_page_activity(&prev_proj, &prev_id, prev_idx);
        let tr =
            self.apply_page_residency_event(&prev_proj, prev_idx, PageResidencyEvent::Blur(act))?;
        let _ = self.select_project_tab(next_tab);
        let next_proj = self.active_project().to_owned();
        let next_idx = self.active_subtab();
        let _ = self.apply_page_residency_event(&next_proj, next_idx, PageResidencyEvent::Focus);
        self.sync_profile_chrome();
        Some(tr)
    }

    /// Transition a `BusyBackground` page to `Hibernated` once its live work completes.
    pub fn notify_background_page_quiesced(
        &mut self,
        project: &str,
        page_idx: usize,
    ) -> Option<PageResidencyTransition> {
        let eff = self.effective_profile_for(project, page_idx);
        let act = PageActivitySnapshot {
            phase_idle: true,
            is_streaming: false,
            pending_approvals: 0,
            pinned_btw: 0,
            memory_tier: eff.memory_tier,
        };
        let tr = self.apply_page_residency_event(
            project,
            page_idx,
            PageResidencyEvent::BackgroundQuiesced(act),
        )?;
        self.sync_profile_chrome();
        Some(tr)
    }

    /// Total estimated dirty heap bytes across all currently `Hibernated` pages.
    pub fn total_hibernated_dirty_bytes(&self) -> usize {
        self.workspace
            .page_buffers
            .values()
            .filter(|b| b.residency == PageResidency::Hibernated)
            .map(HibernatablePageBuffers::estimated_dirty_bytes)
            .sum()
    }

    /// Synchronize L1 Tab profile pills/accents, L2 Page override badges + calm
    /// residency glyphs (`◌`/`●`), and palette profile switcher candidates.
    pub fn sync_profile_chrome(&mut self) {
        let unicode = self.shell.unicode();
        self.shell.chrome.clear_profile_badges();
        let tabs = self.workspace.project_tabs.clone();
        for proj in &tabs {
            let tab_prof = self.workspace.tab_profiles.get(proj);
            let eff =
                EffectiveProfile::resolve(&self.workspace.global_profile, tab_prof, None, false)
                    .ok();
            let accent = tab_prof.and_then(|t| t.accent);
            let profile_pill = eff
                .as_ref()
                .and_then(|e| format_tab_profile_pill(e, unicode));
            if accent.is_some() || profile_pill.is_some() {
                self.shell.chrome.set_workspace_profile_badge(
                    proj.clone(),
                    ChromeTabProfileBadge {
                        accent,
                        profile_pill,
                    },
                );
            }
        }
        let active_proj = self.active_project().to_owned();
        let tab_prof = self.workspace.tab_profiles.get(&active_proj);
        if let Some(st) = self.workspace.host_subtabs.get(&active_proj) {
            for (i, sub) in st.tabs.iter().enumerate() {
                let chrome_page_id = format!("subtab-{i}");
                let override_pill =
                    format_page_override_badge(tab_prof, sub.profile_override.as_ref(), unicode);
                let residency = sub.residency.unwrap_or(PageResidency::Active);
                let has_pinned_btw = self
                    .workspace
                    .active_btw
                    .get(&(active_proj.clone(), sub.id.clone()))
                    .is_some_and(|b| b.pinned);
                if override_pill.is_some() || residency != PageResidency::Active || has_pinned_btw {
                    self.shell.chrome.set_page_profile_badge(
                        chrome_page_id,
                        ChromePageProfileBadge {
                            override_pill,
                            residency,
                            has_pinned_btw,
                        },
                    );
                }
            }
        }
        let palette_profiles: Vec<PaletteProfileEntry> = self
            .workspace
            .named_profiles
            .iter()
            .map(|(name, p)| PaletteProfileEntry {
                name: name.clone(),
                detail: p
                    .model
                    .clone()
                    .or_else(|| p.approval_mode.map(|a| a.as_str().to_owned()))
                    .unwrap_or_default(),
            })
            .collect();
        self.palette.set_profiles(palette_profiles);
        self.sync_synergy_chrome();
        self.dirty = true;
    }

    /// Launch a zero-Tokio read-only `/btw <question>` side-branch in `--mode tui`,
    /// opening an instant right-hand Bento split inheriting parent `Arc<LineageSnapshot>`
    /// with ZERO file copy.
    pub fn launch_tui_btw(
        &mut self,
        question: impl Into<String>,
        parent_session_id: impl Into<String>,
        prefix: Arc<LineageSnapshot>,
        spine: Arc<[SpineEntryV1]>,
        runner: BtwRunnerFn,
    ) -> Result<BtwHandle, String> {
        let q = question.into();
        let req_id = format!("btw-tui-{}", self.next_toast_id());
        let mut req = BtwRequest::new(req_id.clone(), parent_session_id, q.clone());
        req.effective_profile = Some(self.active_effective_profile());

        let shared_extents = prefix.extent_count();
        let shared_bytes: usize = prefix.extents.iter().map(|e| e.effective_len()).sum();
        let engine = BtwEngine::default();
        let handle = engine
            .spawn_read_only(req, prefix, spine, runner, None)
            .map_err(|e| e.to_string())?;

        let proj = self.active_project().to_owned();
        let page_id = self.workspace.ensure_subtabs(&proj).active_id;
        let state_entry = TuiBtwPaneState {
            request_id: req_id,
            question: q.clone(),
            status: BtwStatus::Streaming,
            answer: String::new(),
            error: None,
            shared_prefix_extents: shared_extents,
            shared_prefix_bytes: shared_bytes,
            pinned: true,
        };
        self.workspace
            .active_btw
            .insert((proj, page_id), state_entry);

        let rec = BentoSlotRecord::new("btw", format!("btw · {}", inline_token(&q, 24)))
            .with_status(StatusTone::Running)
            .with_lines([format!("Q: {q}"), "streaming… (Esc cancel)".into()]);
        self.shell.bento.register_slot(rec);
        if !self.shell.bento.freeform.slots().iter().any(|s| s == "btw") {
            let _ = self.shell.bento.split_dir("btw", Direction::Right);
        }
        self.sync_profile_chrome();
        Ok(handle)
    }

    /// Apply a terminal [`BtwReceipt`] to the active `--mode tui` `/btw` Bento split.
    pub fn apply_btw_receipt(&mut self, receipt: &BtwReceipt) {
        let proj = self.active_project().to_owned();
        let page_id = self.workspace.ensure_subtabs(&proj).active_id;
        if let Some(entry) = self.workspace.active_btw.get_mut(&(proj, page_id)) {
            entry.status = receipt.status;
            entry.answer.clone_from(&receipt.answer);
            entry.error.clone_from(&receipt.error);
            entry.pinned = matches!(receipt.status, BtwStatus::Completed);
            let tone = match receipt.status {
                BtwStatus::Completed => StatusTone::Ok,
                BtwStatus::Cancelled => StatusTone::Warn,
                BtwStatus::Failed => StatusTone::Error,
                _ => StatusTone::Running,
            };
            let mut lines = vec![format!("Q: {}", entry.question)];
            if !receipt.answer.is_empty() {
                lines.extend(receipt.answer.lines().take(24).map(str::to_owned));
            } else if let Some(err) = &receipt.error {
                lines.push(format!("error: {err}"));
            } else if matches!(receipt.status, BtwStatus::Cancelled) {
                lines.push("cancelled".into());
            }
            let rec = BentoSlotRecord::new("btw", "btw · side-question")
                .with_status(tone)
                .with_lines(lines);
            self.shell.bento.register_slot(rec);
        }
        if !receipt.answer.is_empty() {
            self.workspace.last_btw_answer = Some(receipt.answer.clone());
        }
        self.sync_profile_chrome();
    }

    /// Cancel/dismiss the active `/btw` side-pane Bento split on the active page.
    pub fn cancel_tui_btw(&mut self) -> bool {
        let proj = self.active_project().to_owned();
        let page_id = self.workspace.ensure_subtabs(&proj).active_id;
        let removed = self.workspace.active_btw.remove(&(proj, page_id)).is_some();
        if self.shell.bento.freeform.slots().iter().any(|s| s == "btw") {
            let _ = self.shell.bento.freeform.close_slot("btw");
            self.shell.bento.slots.remove("btw");
        }
        if removed {
            self.sync_profile_chrome();
        }
        removed
    }

    pub fn active_btw_state(&self) -> Option<&TuiBtwPaneState> {
        let proj = self.active_project();
        let page_id = self
            .workspace
            .host_subtabs
            .get(proj)
            .map(|st| st.active_id.as_str())
            .unwrap_or("main");
        self.workspace
            .active_btw
            .get(&(proj.to_owned(), page_id.to_owned()))
    }

    pub fn copy_last_btw(&self) -> Option<String> {
        self.active_btw_state()
            .filter(|b| !b.answer.trim().is_empty())
            .map(|b| b.answer.clone())
            .or_else(|| self.workspace.last_btw_answer.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_synergy_command_fails_deterministically_and_dashboard_switches_mode() {
        assert_eq!(
            slash::parse("/synergy off").unwrap_err(),
            slash::SlashError::RetiredCommand("synergy")
        );
        let mut state = TuiState::default();
        let cmd = slash::parse("/dashboard").unwrap().unwrap();
        assert_eq!(
            dispatch_slash_command(cmd, &mut state, None),
            SlashDispatchAction::Continue
        );
        assert_eq!(state.shell.mode(), PageViewMode::Dashboard);
        assert_eq!(
            slash::parse("/dag").unwrap().unwrap(),
            SlashCommand::Dashboard
        );
    }

    #[test]
    fn resource_source_index_precedes_oversize_unicode_descriptions() {
        let source = format!("/{}/工作/SKILL.md", "long space/".repeat(40));
        let value = serde_json::json!({"resources":{"skills":[
            {"source":"/first/SKILL.md","description":"界".repeat(MAX_MESSAGE_BYTES)},
            {"source":source,"source_hash":"abc"}
        ]}});
        let formatted = format_resource_view(&value);
        assert!(formatted.len() <= MAX_MESSAGE_BYTES);
        assert!(formatted.contains(&source));
        assert!(formatted.ends_with("[resource detail truncated; source index above]"));
    }
}
