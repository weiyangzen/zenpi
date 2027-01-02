//! Headless host control plane & Zenwork v6.7 command dispatcher (`ZPP-029`, `ZPP-031`).
//!
//! Keeps `dispatch.rs` and `async_loop.rs` safely below the 1,600 prod-LOC cap
//! while executing all lock-free control messages (`tool_delegate_response`,
//! `tool_hook_response`, `set_permission_mode`, `cancel_subagent`, `task_output`,
//! `task_stop`, `register_tools`, `session_router`) OUTSIDE `Mutex<Agent>`.
#![forbid(unsafe_code)]

use std::io::Write;
use std::sync::{Arc, Mutex, mpsc};

use serde_json::{Value, json};

use super::HeadlessError;
use super::async_loop::{write_cached_versioned_response, write_retryable_response};
use super::event_buffer::wake_host;
use super::host_bridge::{
    BuiltinToolFilter, HostHookConfig, HostHookResponse, HostToolBridge, HostToolDelegateResponse,
    HostToolSpec, RuntimePermissionMode, RuntimePermissionState, SubagentCancelRegistry,
};
use super::replay::ReplayState;
use super::session_router::{SessionRouter, SessionRouterConfig};
use super::slim::EventFormat;
use crate::core::Agent;
use crate::core::bg_tasks::BgTaskManager;
use crate::core::history_hydrate::HydrateHistoryRequest;
use crate::core::host_config::HostConfigureRequest;
use crate::protocol::{StdioEvent, StdioResponse, encode_line};

/// Shared lock-free host control plane attached to a headless stdio session.
pub(super) struct HostControlPlane {
    pub(super) bridge: Arc<HostToolBridge>,
    pub(super) permissions: Arc<RuntimePermissionState>,
    pub(super) bg_tasks: Arc<BgTaskManager>,
    pub(super) subagent_cancels: Arc<SubagentCancelRegistry>,
    pub(super) router: SessionRouter,
    outbound_rx: mpsc::Receiver<Value>,
}

impl HostControlPlane {
    pub(super) fn new(max_resident_sessions: usize) -> Self {
        let (tx, rx) = mpsc::channel();
        let bridge = Arc::new(HostToolBridge::new());
        bridge.attach_outbound(tx);
        bridge.attach_wake(wake_host);
        Self {
            bridge,
            permissions: Arc::new(RuntimePermissionState::default()),
            bg_tasks: Arc::new(BgTaskManager::default()),
            subagent_cancels: Arc::new(SubagentCancelRegistry::default()),
            router: SessionRouter::new(SessionRouterConfig::clamped(max_resident_sessions)),
            outbound_rx: rx,
        }
    }

    pub(super) fn attach_to_agent(&mut self, agent: &mut Agent, shared: &Arc<Mutex<Agent>>) {
        agent.attach_host_bridge(Arc::clone(&self.bridge));
        agent.attach_runtime_permissions(Arc::clone(&self.permissions));
        agent.attach_bg_tasks(Arc::clone(&self.bg_tasks));
        agent.attach_subagent_cancels(Arc::clone(&self.subagent_cancels));
        let sid = agent.session().session_id().to_owned();
        let path = agent.session().path().to_path_buf();
        let _ = self.router.register(sid, path, Arc::clone(shared));
    }

    /// Drain lock-free outbound events (`tool_delegate_request`, `tool_delegate_cancel`,
    /// `tool_hook_request`) emitted by worker threads blocked on host replies.
    pub(super) fn drain_outbound<W: Write>(
        &self,
        output: &mut W,
        sequence: &mut u64,
        replay: &mut ReplayState,
    ) -> Result<(), HeadlessError> {
        let mut wrote = false;
        while let Ok(payload) = self.outbound_rx.try_recv() {
            let turn_id = payload
                .get("turn_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let current = *sequence;
            *sequence = sequence.saturating_add(1);
            let mut envelope = StdioEvent::new(current, None, turn_id, payload);
            envelope.project = replay.emission_project.clone();
            let line = encode_line(&envelope)?;
            replay.remember_event(current, line.clone())?;
            output.write_all(line.as_bytes())?;
            wrote = true;
        }
        if wrote {
            output.flush()?;
        }
        Ok(())
    }

    /// Cancel all pending delegated host tools, hooks, subagents, and background tasks.
    pub(super) fn shutdown_all(&self, reason: &str) {
        self.bridge.cancel_all(reason);
        self.subagent_cancels.cancel_all();
        self.bg_tasks.stop_all();
    }
}

/// Dispatch a Zenwork v6.7 host control command (`Command::HostControl`).
/// Interactive replies (`tool_delegate_response`, `tool_hook_response`,
/// `set_permission_mode`, `cancel_subagent`, `task_output`, `task_stop`,
/// `register_tools`, `session_router`) NEVER acquire `Mutex<Agent>`.
#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_host_control<W: Write>(
    kind: &str,
    payload: Value,
    id: Option<String>,
    request_version: u16,
    shared: &Arc<Mutex<Agent>>,
    host: &mut HostControlPlane,
    output: &mut W,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    match kind {
        // ---- Lock-free interactive replies & controls (NEVER block on Mutex<Agent>) ----
        "tool_delegate_response" => {
            let parsed: Result<HostToolDelegateResponse, _> = serde_json::from_value(payload);
            let resp = match parsed {
                Ok(reply) => {
                    let call_id = reply.call_id.clone();
                    let matched = host.bridge.resolve_delegate(reply);
                    wake_host();
                    if matched {
                        StdioResponse::success(
                            id,
                            kind,
                            Some(json!({ "call_id": call_id, "resolved": true })),
                        )
                    } else {
                        StdioResponse::error_with_code(
                            id,
                            kind,
                            "unknown_delegate_call",
                            format!("no pending delegated tool call `{call_id}`"),
                        )
                    }
                }
                Err(err) => StdioResponse::error_with_code(
                    id,
                    kind,
                    "invalid_request",
                    format!("invalid tool_delegate_response: {err}"),
                ),
            };
            write_cached_versioned_response(output, resp, request_version, replay)
        }
        "tool_hook_response" => {
            let parsed: Result<HostHookResponse, _> = serde_json::from_value(payload);
            let resp = match parsed {
                Ok(reply) => {
                    let hook_id = reply.hook_id.clone();
                    let matched = host.bridge.resolve_hook(reply);
                    wake_host();
                    if matched {
                        StdioResponse::success(
                            id,
                            kind,
                            Some(json!({ "hook_id": hook_id, "resolved": true })),
                        )
                    } else {
                        StdioResponse::error_with_code(
                            id,
                            kind,
                            "unknown_hook_id",
                            format!("no pending host hook `{hook_id}`"),
                        )
                    }
                }
                Err(err) => StdioResponse::error_with_code(
                    id,
                    kind,
                    "invalid_request",
                    format!("invalid tool_hook_response: {err}"),
                ),
            };
            write_cached_versioned_response(output, resp, request_version, replay)
        }
        "set_permission_mode" => {
            let raw_mode = payload
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let resp = match RuntimePermissionMode::parse(raw_mode) {
                Some(next) => {
                    let prev = host.permissions.set_mode(next);
                    StdioResponse::success(
                        id,
                        kind,
                        Some(json!({
                            "previous_mode": prev.as_str(),
                            "mode": next.as_str(),
                        })),
                    )
                }
                None => StdioResponse::error_with_code(
                    id,
                    kind,
                    "invalid_permission_mode",
                    format!(
                        "unsupported permission mode `{raw_mode}` (expected plan, build, edit, or yolo)"
                    ),
                ),
            };
            write_cached_versioned_response(output, resp, request_version, replay)
        }
        "register_tools" => {
            let tools: Result<Vec<HostToolSpec>, _> = payload
                .get("tools")
                .cloned()
                .map(serde_json::from_value)
                .unwrap_or_else(|| Ok(Vec::new()));
            let builtin_filter: Result<Option<BuiltinToolFilter>, _> = payload
                .get("builtin_filter")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose();
            let hooks: Result<Option<HostHookConfig>, _> = payload
                .get("hooks")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose();
            let resp = match (tools, builtin_filter, hooks) {
                (Ok(tools), Ok(filter), Ok(hook_cfg)) => {
                    match host.bridge.register_tools(tools, filter, hook_cfg) {
                        Ok(names) => StdioResponse::success(
                            id,
                            kind,
                            Some(json!({
                                "registered_tools": names,
                                "hooks": host.bridge.hook_config(),
                            })),
                        ),
                        Err(msg) => {
                            StdioResponse::error_with_code(id, kind, "invalid_host_tools", msg)
                        }
                    }
                }
                (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => StdioResponse::error_with_code(
                    id,
                    kind,
                    "invalid_request",
                    format!("invalid register_tools payload: {e}"),
                ),
            };
            write_cached_versioned_response(output, resp, request_version, replay)
        }
        "cancel_subagent" => {
            let agent_id = payload
                .get("agent_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let reg_cancelled = host.subagent_cancels.cancel(agent_id);
            let worker_cancelled =
                crate::dag::cancel_worker(agent_id, agent_id, Some("host_cancel_subagent"))
                    .unwrap_or(false);
            let cancelled = reg_cancelled || worker_cancelled;
            write_cached_versioned_response(
                output,
                StdioResponse::success(
                    id,
                    kind,
                    Some(json!({ "agent_id": agent_id, "cancelled": cancelled })),
                ),
                request_version,
                replay,
            )
        }
        "task_output" => {
            let task_id = payload
                .get("task_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let stdout_off = payload
                .get("stdout_offset")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let stderr_off = payload
                .get("stderr_offset")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let resp = match host.bg_tasks.read_output(task_id, stdout_off, stderr_off) {
                Ok(out) => StdioResponse::success(id, kind, serde_json::to_value(out).ok()),
                Err(msg) => StdioResponse::error_with_code(id, kind, "unknown_task", msg),
            };
            write_cached_versioned_response(output, resp, request_version, replay)
        }
        "task_stop" => {
            let task_id = payload
                .get("task_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let resp = match host.bg_tasks.stop_task(task_id) {
                Ok(info) => StdioResponse::success(id, kind, serde_json::to_value(info).ok()),
                Err(msg) => StdioResponse::error_with_code(id, kind, "unknown_task", msg),
            };
            write_cached_versioned_response(output, resp, request_version, replay)
        }
        "session_router" => {
            let action = payload
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("list");
            let resp = match action {
                "register" => {
                    let raw_path = payload
                        .get("session_path")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let requested_id = payload
                        .get("session_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    match raw_path {
                        None => StdioResponse::error_with_code(
                            id,
                            kind,
                            "missing_field",
                            "session_router register requires `session_path`",
                        ),
                        Some(path_str) => match shared.try_lock() {
                            Ok(agent) => {
                                let dest = std::path::PathBuf::from(path_str);
                                match crate::session::SessionStore::open(&dest)
                                    .map_err(crate::core::AgentError::from)
                                    .and_then(|store| agent.spawn_sibling_agent(store))
                                {
                                    Ok(sibling) => {
                                        let sid =
                                            requested_id.map(str::to_owned).unwrap_or_else(|| {
                                                sibling.session().session_id().to_owned()
                                            });
                                        drop(agent);
                                        let sibling_arc = Arc::new(Mutex::new(sibling));
                                        let eviction = {
                                            let mut guard = sibling_arc
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner());
                                            guard.attach_host_bridge(Arc::clone(&host.bridge));
                                            guard.attach_runtime_permissions(Arc::clone(
                                                &host.permissions,
                                            ));
                                            guard.attach_bg_tasks(Arc::clone(&host.bg_tasks));
                                            guard.attach_subagent_cancels(Arc::clone(
                                                &host.subagent_cancels,
                                            ));
                                            host.router.register(
                                                sid.clone(),
                                                dest.clone(),
                                                Arc::clone(&sibling_arc),
                                            )
                                        };
                                        StdioResponse::success(
                                            id,
                                            kind,
                                            Some(json!({
                                                "registered": true,
                                                "session_id": sid,
                                                "session_path": dest.display().to_string(),
                                                "resident_count": eviction.resident_count,
                                                "evicted_session_ids": eviction.evicted_session_ids,
                                            })),
                                        )
                                    }
                                    Err(err) => StdioResponse::error_with_code(
                                        id,
                                        kind,
                                        err.code(),
                                        err.to_string(),
                                    ),
                                }
                            }
                            Err(_) => {
                                return write_retryable_response(
                                    output,
                                    StdioResponse::error_with_code(
                                        id,
                                        kind,
                                        "agent_busy",
                                        "session_router register cannot clone active session while busy",
                                    )
                                    .for_version(request_version),
                                    replay,
                                );
                            }
                        },
                    }
                }
                "list" => StdioResponse::success(
                    id,
                    kind,
                    Some(json!({
                        "active_session_id": host.router.active_session_id(),
                        "max_resident_sessions": host.router.max_resident_sessions(),
                        "sessions": host.router.summaries(),
                    })),
                ),
                "evict" => {
                    let sid = payload
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    match host.router.evict_session(sid) {
                        Ok(evicted) => StdioResponse::success(
                            id,
                            kind,
                            Some(json!({ "session_id": sid, "evicted": evicted })),
                        ),
                        Err(msg) => StdioResponse::error_with_code(id, kind, "session_pinned", msg),
                    }
                }
                other => StdioResponse::error_with_code(
                    id,
                    kind,
                    "invalid_request",
                    format!("unknown session_router action `{other}`"),
                ),
            };
            write_cached_versioned_response(output, resp, request_version, replay)
        }
        // ---- Idle-session mutations (acquire Mutex<Agent> via try_lock) ----
        "configure" | "switch_model_config" => {
            let parsed: Result<HostConfigureRequest, _> = serde_json::from_value(payload);
            let req = match parsed {
                Ok(req) => req,
                Err(err) => {
                    return write_cached_versioned_response(
                        output,
                        StdioResponse::error_with_code(
                            id,
                            kind,
                            "invalid_request",
                            format!("invalid {kind} payload: {err}"),
                        ),
                        request_version,
                        replay,
                    );
                }
            };
            if let Some(fmt_str) = req.event_format.as_deref()
                && let Some(fmt) = EventFormat::parse(fmt_str)
            {
                replay.event_format = fmt;
            }
            match shared.try_lock() {
                Ok(mut agent) => match agent.apply_host_configure(&req) {
                    Ok(receipt) => write_cached_versioned_response(
                        output,
                        StdioResponse::success(id, kind, serde_json::to_value(receipt).ok()),
                        request_version,
                        replay,
                    ),
                    Err(err) => write_cached_versioned_response(
                        output,
                        StdioResponse::error_with_code(id, kind, err.code(), err.to_string()),
                        request_version,
                        replay,
                    ),
                },
                Err(_) => write_retryable_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        kind,
                        "agent_busy",
                        "configure cannot run while a turn owns the session",
                    )
                    .for_version(request_version),
                    replay,
                ),
            }
        }
        "hydrate_history" | "import_history" => {
            let parsed: Result<HydrateHistoryRequest, _> = serde_json::from_value(payload);
            let req = match parsed {
                Ok(req) => req,
                Err(err) => {
                    return write_cached_versioned_response(
                        output,
                        StdioResponse::error_with_code(
                            id,
                            kind,
                            "invalid_request",
                            format!("invalid {kind} payload: {err}"),
                        ),
                        request_version,
                        replay,
                    );
                }
            };
            match shared.try_lock() {
                Ok(mut agent) => match agent.hydrate_history(&req) {
                    Ok(receipt) => write_cached_versioned_response(
                        output,
                        StdioResponse::success(id, kind, serde_json::to_value(receipt).ok()),
                        request_version,
                        replay,
                    ),
                    Err(err) => write_cached_versioned_response(
                        output,
                        StdioResponse::error_with_code(id, kind, err.code(), err.to_string()),
                        request_version,
                        replay,
                    ),
                },
                Err(_) => write_retryable_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        kind,
                        "agent_busy",
                        "hydrate_history cannot run while a turn owns the session",
                    )
                    .for_version(request_version),
                    replay,
                ),
            }
        }
        "rewind" | "truncate_after" | "fork" => {
            let target_id = payload
                .get("target_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let dest_opt = payload
                .get("destination")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from);
            let want_independent = kind == "fork"
                && (dest_opt.is_some()
                    || payload
                        .get("new_session")
                        .and_then(Value::as_bool)
                        .unwrap_or(false));
            match shared.try_lock() {
                Ok(mut agent) => {
                    if want_independent {
                        let dest = dest_opt.unwrap_or_else(|| {
                            let parent_dir = agent
                                .session()
                                .path()
                                .parent()
                                .unwrap_or_else(|| std::path::Path::new("."));
                            parent_dir.join(format!(
                                "fork-{}-{}.jsonl",
                                agent.session().session_id(),
                                crate::session::unix_time_ms()
                            ))
                        });
                        match agent.fork_independent_session(target_id, &dest) {
                            Ok((mut sibling, receipt)) => {
                                drop(agent);
                                sibling.attach_host_bridge(Arc::clone(&host.bridge));
                                sibling.attach_runtime_permissions(Arc::clone(&host.permissions));
                                sibling.attach_bg_tasks(Arc::clone(&host.bg_tasks));
                                sibling.attach_subagent_cancels(Arc::clone(&host.subagent_cancels));
                                let sid = receipt.session_id.clone();
                                let sibling_arc = Arc::new(Mutex::new(sibling));
                                let _ = host.router.register(sid, dest, sibling_arc);
                                write_cached_versioned_response(
                                    output,
                                    StdioResponse::success(
                                        id,
                                        kind,
                                        serde_json::to_value(receipt).ok(),
                                    ),
                                    request_version,
                                    replay,
                                )
                            }
                            Err(err) => write_cached_versioned_response(
                                output,
                                StdioResponse::error_with_code(
                                    id,
                                    kind,
                                    err.code(),
                                    err.to_string(),
                                ),
                                request_version,
                                replay,
                            ),
                        }
                    } else {
                        match agent.rewind_to_turn(target_id) {
                            Ok(receipt) => write_cached_versioned_response(
                                output,
                                StdioResponse::success(
                                    id,
                                    kind,
                                    serde_json::to_value(receipt).ok(),
                                ),
                                request_version,
                                replay,
                            ),
                            Err(err) => write_cached_versioned_response(
                                output,
                                StdioResponse::error_with_code(
                                    id,
                                    kind,
                                    err.code(),
                                    err.to_string(),
                                ),
                                request_version,
                                replay,
                            ),
                        }
                    }
                }
                Err(_) => write_retryable_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        kind,
                        "agent_busy",
                        "rewind/fork cannot run while a turn owns the session",
                    )
                    .for_version(request_version),
                    replay,
                ),
            }
        }
        "compact" => {
            let instructions = payload
                .get("instructions")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match shared.try_lock() {
                Ok(mut agent) => {
                    match agent.compact_context_with_instructions(instructions.as_deref(), || false)
                    {
                        Ok(report) => write_cached_versioned_response(
                            output,
                            StdioResponse::success(id, kind, serde_json::to_value(report).ok()),
                            request_version,
                            replay,
                        ),
                        Err(err) => write_cached_versioned_response(
                            output,
                            StdioResponse::error_with_code(id, kind, err.code(), err.to_string()),
                            request_version,
                            replay,
                        ),
                    }
                }
                Err(_) => write_retryable_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        kind,
                        "agent_busy",
                        "compact cannot run while a turn owns the session",
                    )
                    .for_version(request_version),
                    replay,
                ),
            }
        }
        other => write_cached_versioned_response(
            output,
            StdioResponse::error_with_code(
                id,
                other,
                "unknown_command",
                format!("unsupported host control command `{other}`"),
            ),
            request_version,
            replay,
        ),
    }
}
