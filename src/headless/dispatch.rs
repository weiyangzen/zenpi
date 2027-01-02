//! Line-by-line asynchronous JSONL request admission, routing, and submission.

use std::{
    collections::{HashMap, VecDeque},
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
};

use serde_json::json;

use super::HeadlessError;
use super::async_loop::{
    PendingInputResponse, active_turn_job, cancel_pending_steer_by_id,
    cancel_pending_steers_for_job, input_response, queue_slash_command, request_in_flight,
    runtime_error_details, write_cached_versioned_response, write_retryable_response,
    write_runtime_rejection,
};
use super::dispatch_slash::{
    SlashDispatchError, SlashExecution, admission_error, checkpoint_response,
    execute_headless_slash, handle_command, mailbox_response, slash_execution_response,
    unsupported_session_maintenance_parse_error,
};
use super::event_buffer::{
    AsyncProcessResult, AsyncRequest, AsyncTurn, AsyncWork, PendingSteer, enqueue_pending_steer,
    event_mailbox_headless_error, write_cached_response, write_response,
};
use super::replay::{
    ReplayState, RequestIdAdmission, is_runtime_intent_request, replay_terminal_line,
    request_fingerprint,
};
use super::views::{
    collect_resource_snapshot_at, open_session_path_with_commit,
    resume_last_session_view_with_commit, serialized_agent_snapshot, serialized_resource_snapshot,
    validate_existing_session_path,
};
use crate::{
    core::{Agent, AgentError, TurnInputRequest},
    project_workspace::{ProjectContext, ProjectOwnerPool},
    protocol::{Command, StdioResponse, parse_line},
};

#[allow(clippy::too_many_arguments)]
pub(super) fn process_async_line<W, F>(
    line: String,
    shared: &Arc<Mutex<Agent>>,
    pool: &mut ProjectOwnerPool,
    project: &ProjectContext,
    input_port: &crate::input_queue::InputPort,
    pending_inputs: &mut Vec<PendingInputResponse>,
    approval: Option<&crate::approval::ApprovalCoordinator>,
    runner: &crate::runtime::BackgroundRunner<AsyncRequest, AsyncProcessResult, AgentError, F>,
    jobs: &mut HashMap<crate::runtime::JobId, AsyncWork>,
    request_to_job: &mut HashMap<String, crate::runtime::JobId>,
    pending_steers: &mut VecDeque<PendingSteer>,
    pending_shutdown: &mut Option<(Option<String>, String, u16)>,
    host: &mut super::dispatch_host::HostControlPlane,
    output: &mut W,
    event_sequence: &mut u64,
    replay: &mut ReplayState,
    stopping: &mut bool,
) -> Result<(), HeadlessError>
where
    W: Write,
    F: Fn(
            AsyncRequest,
            crate::runtime::CancellationToken,
        ) -> Result<AsyncProcessResult, AgentError>
        + Send
        + Sync
        + 'static,
{
    replay.emission_project = Some(project.clone());
    if line.trim().is_empty() {
        return Ok(());
    }
    let request = match parse_line(line.trim_end_matches('\r')) {
        Ok(request) => request,
        Err(error) => {
            write_response(
                output,
                StdioResponse::error_with_code(None, "invalid", error.code(), error.to_string()),
            )?;
            return Ok(());
        }
    };
    let id = request.id().map(str::to_owned);
    let name = request.kind.clone();
    let request_version = request.schema_version;
    let fingerprint = request_fingerprint(&request)?;
    // Validate before consulting the cache. A reused ID must not let an
    // unsupported schema or malformed payload silently replay an old result.
    let parsed_command = request
        .clone()
        .into_command()
        .and_then(|command| queue_slash_command(command, &input_port.session_id(), id.as_deref()));
    match replay.admit(id.as_deref(), &fingerprint)? {
        RequestIdAdmission::Replay => {
            if let Some(request_id) = id.as_deref()
                && let Some(cached) = replay.cached_line(request_id)
            {
                output.write_all(replay_terminal_line(cached, request_version)?.as_bytes())?;
                output.flush()?;
                return Ok(());
            }
        }
        RequestIdAdmission::Conflict => {
            write_response(
                output,
                StdioResponse::error_with_code(
                    id,
                    name,
                    if is_runtime_intent_request(&request) {
                        "runtime_intent_conflict"
                    } else {
                        "request_id_conflict"
                    },
                    "request ID was already used for a different request",
                )
                .for_version(request_version),
            )?;
            return Ok(());
        }
        RequestIdAdmission::InFlightSame => {
            write_response(
                output,
                StdioResponse::error_with_code(
                    id,
                    name,
                    "duplicate_request_in_flight",
                    "request ID is already in flight",
                )
                .for_version(request_version),
            )?;
            return Ok(());
        }
        RequestIdAdmission::New => {}
        admission => {
            write_response(
                output,
                admission_error(id, name, admission).for_version(request_version),
            )?;
            return Ok(());
        }
    }
    if let Some(id) = &id {
        replay.request_projects.insert(id.clone(), project.clone());
    }
    let command = match parsed_command {
        Ok(command) => command,
        Err(error) => {
            write_cached_response(
                output,
                StdioResponse::error_with_code(id, name, error.code(), error.to_string())
                    .for_version(request_version),
                replay,
            )?;
            return Ok(());
        }
    };
    if request
        .project_id
        .as_deref()
        .is_some_and(|id| id != project.project_id)
    {
        write_cached_versioned_response(
            output,
            StdioResponse::error_with_code(
                id,
                name,
                "project_mismatch",
                "request project is not selected",
            ),
            request_version,
            replay,
        )?;
        return Ok(());
    }
    let routed_owner = request
        .session_id
        .as_deref()
        .and_then(|sid| host.router.resolve(Some(sid)));
    let routed_project = routed_owner.as_ref().map(|owner| {
        let mut p = project.clone();
        if let Ok(guard) = owner.try_lock() {
            p.session_id = guard.session().session_id().to_owned();
        }
        p
    });
    if let Some(ref rp) = routed_project {
        replay.emission_project = Some(rp.clone());
    }
    let project = routed_project.as_ref().unwrap_or(project);
    let shared = routed_owner.as_ref().unwrap_or(shared);
    match command {
        Command::ToolOutput(request) => {
            if !jobs.is_empty() || !pending_inputs.is_empty() || !pending_steers.is_empty() {
                write_cached_versioned_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        "tool_output",
                        "output_busy",
                        "output control requires an idle owner",
                    ),
                    request_version,
                    replay,
                )?;
                return Ok(());
            }
            let (request, events, turn_id) = AsyncRequest::tool_output(request);
            let job = match runner.try_submit(request.with_owner(shared, project)) {
                Ok(job) => job,
                Err(error) => {
                    write_runtime_rejection(
                        output,
                        id,
                        "tool_output",
                        error,
                        request_version,
                        replay,
                    )?;
                    return Ok(());
                }
            };
            jobs.insert(
                job,
                AsyncWork {
                    id: id.clone(),
                    command: "tool_output",
                    project: project.clone(),
                    version: request_version,
                    events,
                    turn_id,
                },
            );
            if let Some(id) = id {
                request_to_job.insert(id, job);
            }
        }
        Command::Tree(request) => {
            if !jobs.is_empty() || !pending_inputs.is_empty() || !pending_steers.is_empty() {
                write_cached_versioned_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        "tree",
                        "tree_rejected",
                        "tree control requires an idle host with no queued work",
                    ),
                    request_version,
                    replay,
                )?;
                return Ok(());
            }
            if matches!(request.tree, crate::protocol::TreeAction::List { .. }) {
                let result = shared
                    .try_lock()
                    .map_err(|_| "tree control requires an idle owner".to_owned())
                    .and_then(|mut agent| {
                        agent
                            .tree_request(request, &|| false)
                            .map_err(|e| e.to_string())
                    });
                let response = match result {
                    Ok(value) => StdioResponse::success(id, "tree", Some(value)),
                    Err(error) => {
                        StdioResponse::error_with_code(id, "tree", "tree_rejected", error)
                    }
                };
                write_cached_versioned_response(output, response, request_version, replay)?;
            } else {
                let (request, events, turn_id) = AsyncRequest::tree(request);
                let job = match runner.try_submit(request.with_owner(shared, project)) {
                    Ok(job) => job,
                    Err(error) => {
                        write_runtime_rejection(
                            output,
                            id,
                            "tree",
                            error,
                            request_version,
                            replay,
                        )?;
                        return Ok(());
                    }
                };
                jobs.insert(
                    job,
                    AsyncWork {
                        id: id.clone(),
                        command: "tree",
                        project: project.clone(),
                        version: request_version,
                        events,
                        turn_id,
                    },
                );
                if let Some(id) = id {
                    request_to_job.insert(id, job);
                }
            }
        }
        Command::Project(control) => {
            use crate::protocol::ProjectControl;
            let result = match control {
                ProjectControl::List {} => Ok(false),
                ProjectControl::Open { cwd } => {
                    pool.open(cwd.as_deref().map(Path::new)).map(|outcome| {
                        matches!(outcome, crate::project_workspace::OpenOutcome::Cancelled)
                    })
                }
                ProjectControl::Select { id } => pool.select(&id).map(|()| false),
                ProjectControl::Close { id } => {
                    if jobs.values().any(|work| work.project.project_id == id)
                        || pending_steers
                            .iter()
                            .any(|work| work.project.project_id == id)
                        || pending_inputs
                            .iter()
                            .any(|work| work.project.project_id == id)
                    {
                        Err("project has admitted work; cancel or wait before closing".into())
                    } else {
                        pool.close(&id).map(|()| false)
                    }
                }
            };
            let response = match result {
                Ok(cancelled) => {
                    replay.emission_project = Some(pool.active_context().clone());
                    if let Some(id) = &id {
                        replay
                            .request_projects
                            .insert(id.clone(), pool.active_context().clone());
                    }
                    StdioResponse::success(
                        id,
                        name,
                        Some(json!({"workspace": pool.workspace(), "cancelled": cancelled})),
                    )
                }
                Err(error) => StdioResponse::error_with_code(id, name, "project_error", error),
            };
            write_cached_versioned_response(output, response, request_version, replay)?;
        }
        Command::InputQueue(request) => {
            let result = match shared.try_lock() {
                Ok(mut agent) => Some(
                    agent
                        .input_queue_request(request)
                        .map_err(|e| e.to_string()),
                ),
                Err(_) if pending_inputs.len() >= 32 => {
                    Some(Err("input ticket capacity exceeded".into()))
                }
                Err(_) => match input_port.submit(request) {
                    Ok(ticket) => {
                        pending_inputs.push(PendingInputResponse {
                            project: project.clone(),
                            id: id.clone(),
                            version: request_version,
                            ticket,
                        });
                        None
                    }
                    Err(error) => Some(Err(error)),
                },
            };
            if let Some(result) = result {
                write_cached_versioned_response(
                    output,
                    input_response(id, result),
                    request_version,
                    replay,
                )?;
            }
        }
        Command::Slash { input } => {
            if crate::slash::resource_input_candidate(&input)
                || crate::slash::resource_control(&input).is_some()
                || input.trim() == "/compact"
            {
                let control = crate::slash::resource_control(&input)
                    .or_else(|| (input.trim() == "/compact").then_some("compact"));
                let (request, events, started_turn_id) = if control.is_some() {
                    AsyncRequest::resource_control(input)
                } else {
                    AsyncRequest::new(TurnInputRequest::new(input))
                };
                let job_id = match runner.try_submit(request.with_owner(shared, project)) {
                    Ok(job_id) => job_id,
                    Err(error) => {
                        write_runtime_rejection(
                            output,
                            id,
                            name.as_str(),
                            error,
                            request_version,
                            replay,
                        )?;
                        return Ok(());
                    }
                };
                jobs.insert(
                    job_id,
                    AsyncWork {
                        project: project.clone(),
                        id: id.clone(),
                        command: control.unwrap_or("prompt"),
                        version: request_version,
                        events,
                        turn_id: started_turn_id,
                    },
                );
                if let Some(id) = id {
                    request_to_job.insert(id, job_id);
                }
                return Ok(());
            }
            if let Some(cost_req) = crate::slash::cost_control(&input) {
                let response = match cost_req {
                    Err(msg) => StdioResponse::error_with_code(id, "cost", "command_error", msg),
                    Ok(()) => match shared.try_lock() {
                        Ok(agent) => {
                            let snap = agent.snapshot();
                            let stats = crate::trajectory::Trajectory::from_turn_views(
                                agent.iter_history_views(),
                                None,
                            )
                            .stats;
                            let model_id = snap.model.as_deref().unwrap_or("");
                            let usage = crate::backend::Usage {
                                input_tokens: stats.input_tokens,
                                output_tokens: stats.output_tokens,
                                total_tokens: stats.total_tokens(),
                                cache_read_tokens: stats.cache_read_tokens,
                                cache_write_tokens: stats.cache_write_tokens,
                                reasoning_tokens: stats.reasoning_tokens,
                            };
                            let registry =
                                crate::providers::registry::ModelRegistry::default_static();
                            let cost_usd = [
                                snap.backend.as_str(),
                                "openai",
                                "openai-codex",
                                "anthropic",
                                "google",
                            ]
                            .into_iter()
                            .find_map(|provider| {
                                registry
                                    .resolve(provider, model_id)
                                    .ok()
                                    .and_then(|desc| desc.estimate_cost_micro_usd(&usage))
                            })
                            .map(|micros| micros as f64 / 1_000_000.0)
                            .unwrap_or(0.0);
                            StdioResponse::success(
                                id,
                                "cost",
                                Some(json!({
                                    "command": "cost",
                                    "model": snap.model,
                                    "input_tokens": stats.input_tokens,
                                    "output_tokens": stats.output_tokens,
                                    "cached_tokens": stats.cache_read_tokens,
                                    "cost_usd": cost_usd,
                                })),
                            )
                        }
                        Err(_) => StdioResponse::error_with_code(
                            id,
                            "cost",
                            "agent_busy",
                            "cost snapshot is temporarily unavailable while the agent is busy",
                        ),
                    },
                };
                write_cached_versioned_response(output, response, request_version, replay)?;
                return Ok(());
            }
            if let Some(agent_req) = crate::slash::agent_control(&input) {
                let response = match agent_req {
                    Err(msg) => StdioResponse::error_with_code(id, "agent", "command_error", msg),
                    Ok(action) => match action {
                        crate::slash::AgentControlAction::List
                        | crate::slash::AgentControlAction::Status { .. } => {
                            let snapshots = crate::dag::worker_snapshots();
                            StdioResponse::success(
                                id,
                                "agent",
                                Some(json!({
                                    "command": "agent",
                                    "workers": snapshots,
                                    "comm_ring_bytes": crate::dag::host_comm_ring_bytes(),
                                })),
                            )
                        }
                        crate::slash::AgentControlAction::Cancel { node, reason } => {
                            let target_id = crate::dag::worker_snapshots()
                                .into_iter()
                                .find(|s| s.preview.agent_id == node)
                                .and_then(|s| s.preview.active_turn_id)
                                .unwrap_or_else(|| format!("{node}-1"));
                            match crate::dag::cancel_worker(&node, &target_id, reason.as_deref()) {
                                Ok(delivered) => StdioResponse::success(
                                    id,
                                    "agent",
                                    Some(
                                        json!({ "command": "agent", "node": node, "cancelled": delivered }),
                                    ),
                                ),
                                Err(err) => {
                                    StdioResponse::error_with_code(id, "agent", "agent_error", err)
                                }
                            }
                        }
                        _ => StdioResponse::error_with_code(
                            id,
                            "agent",
                            "unsupported_command",
                            "interactive subagent control is owned by the host UI",
                        ),
                    },
                };
                write_cached_versioned_response(output, response, request_version, replay)?;
                return Ok(());
            }
            let parsed = match crate::slash::route_input(&input) {
                Ok(crate::slash::InputRoute::Slash(command)) => command,
                Ok(crate::slash::InputRoute::Prompt(_)) => {
                    write_cached_response(
                        output,
                        StdioResponse::error_with_code(
                            id,
                            name,
                            "invalid_command",
                            "command input must begin with `/`",
                        )
                        .for_version(request_version),
                        replay,
                    )?;
                    return Ok(());
                }
                Ok(crate::slash::InputRoute::UserShell(input)) => {
                    let (request, events, started_turn_id) = AsyncRequest::user_shell(input);
                    let job_id = match runner.try_submit(request.with_owner(shared, project)) {
                        Ok(job_id) => job_id,
                        Err(error) => {
                            write_runtime_rejection(
                                output,
                                id,
                                name.as_str(),
                                error,
                                request_version,
                                replay,
                            )?;
                            return Ok(());
                        }
                    };
                    jobs.insert(
                        job_id,
                        AsyncWork {
                            project: project.clone(),
                            id: id.clone(),
                            command: "user_shell",
                            version: request_version,
                            events,
                            turn_id: started_turn_id,
                        },
                    );
                    if let Some(request_id) = id {
                        request_to_job.insert(request_id, job_id);
                    }
                    return Ok(());
                }
                Err(error) => {
                    let special = unsupported_session_maintenance_parse_error(&error);
                    let code = if matches!(error, crate::slash::SlashError::RetiredCommand(_)) {
                        "retired_command"
                    } else if special.is_some() {
                        "unsupported_command"
                    } else {
                        "command_error"
                    };
                    let message = special.unwrap_or_else(|| error.to_string());
                    write_cached_response(
                        output,
                        StdioResponse::error_with_code(id, name, code, message)
                            .for_version(request_version),
                        replay,
                    )?;
                    return Ok(());
                }
            };
            let command_name = parsed.name();
            if let crate::slash::SlashCommand::Approve {
                id: approval_id,
                decision,
            } = parsed
            {
                let (decision, remember) = match decision {
                    crate::slash::ApproveDecision::Once => {
                        (crate::approval::ApprovalDecision::Allow, false)
                    }
                    crate::slash::ApproveDecision::Always => {
                        (crate::approval::ApprovalDecision::Allow, true)
                    }
                    crate::slash::ApproveDecision::Deny => {
                        (crate::approval::ApprovalDecision::Deny, false)
                    }
                };
                let Some(approval) = approval else {
                    write_cached_versioned_response(
                        output,
                        StdioResponse::error_with_code(
                            id,
                            command_name,
                            "approval_unavailable",
                            "no tool registry or approval coordinator is configured",
                        ),
                        request_version,
                        replay,
                    )?;
                    return Ok(());
                };
                match approval.respond_with_request(crate::approval::ApprovalResponse {
                    request_id: approval_id.clone(),
                    decision,
                    remember,
                    message: None,
                }) {
                    Ok(request) => write_cached_versioned_response(
                        output,
                        StdioResponse::success(
                            id,
                            command_name,
                            Some(json!({
                                "command": "approve",
                                "route": "local",
                                "accepted": true,
                                "approval_id": approval_id,
                                "policy_digest": request.policy_digest,
                                "lease_id": request.lease_id,
                                "decision": decision,
                                "remember": remember,
                            })),
                        ),
                        request_version,
                        replay,
                    )?,
                    Err(error) => write_cached_versioned_response(
                        output,
                        StdioResponse::error_with_code(
                            id,
                            command_name,
                            "approval_error",
                            error.to_string(),
                        ),
                        request_version,
                        replay,
                    )?,
                }
                return Ok(());
            }
            if matches!(
                &parsed,
                crate::slash::SlashCommand::Session {
                    action: crate::slash::SessionAction::New
                }
            ) {
                let busy_reasons: Vec<&str> = [
                    jobs.values()
                        .any(|work| work.project.project_id == project.project_id)
                        .then_some("active request"),
                    pending_inputs
                        .iter()
                        .any(|work| work.project.project_id == project.project_id)
                        .then_some("pending inputs"),
                    pending_steers
                        .iter()
                        .any(|work| work.project.project_id == project.project_id)
                        .then_some("pending steers"),
                ]
                .into_iter()
                .flatten()
                .collect();
                let busy = !busy_reasons.is_empty();
                if busy {
                    write_retryable_response(
                        output,
                        StdioResponse::error_with_code(
                            id,
                            command_name,
                            "agent_busy",
                            format!("new session blocked by: {}", busy_reasons.join(", ")),
                        )
                        .for_version(request_version),
                        replay,
                    )?;
                    return Ok(());
                }
                let plan = match pool.new_session_plan(
                    &project.project_id,
                    id.clone(),
                    fingerprint.clone(),
                    request_version,
                ) {
                    Ok(plan) => plan,
                    Err(error) => {
                        write_cached_versioned_response(
                            output,
                            StdioResponse::error_with_code(
                                id,
                                command_name,
                                "session_new_failed",
                                error,
                            ),
                            request_version,
                            replay,
                        )?;
                        return Ok(());
                    }
                };
                let (mut request, events, turn_id) = AsyncRequest::new(TurnInputRequest::new(""));
                request.turn = AsyncTurn::NewSession(plan);
                let job_id = match runner.try_submit(request.with_owner(shared, project)) {
                    Ok(job_id) => job_id,
                    Err(error) => {
                        write_runtime_rejection(
                            output,
                            id,
                            command_name,
                            error,
                            request_version,
                            replay,
                        )?;
                        return Ok(());
                    }
                };
                jobs.insert(
                    job_id,
                    AsyncWork {
                        project: project.clone(),
                        id: id.clone(),
                        command: "new",
                        version: request_version,
                        events,
                        turn_id,
                    },
                );
                if let Some(id) = id {
                    request_to_job.insert(id, job_id);
                }
                return Ok(());
            }
            let session_open = matches!(
                &parsed,
                crate::slash::SlashCommand::Session {
                    action: crate::slash::SessionAction::Open { .. }
                        | crate::slash::SessionAction::ResumeLast
                }
            );
            if session_open && (!jobs.is_empty() || !pending_steers.is_empty()) {
                write_retryable_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        command_name,
                        "agent_busy",
                        "session cannot be opened while requests are queued or running",
                    )
                    .for_version(request_version),
                    replay,
                )?;
                return Ok(());
            }
            // Local inspection belongs to the admitted project even while its
            // Agent is locked by a provider turn. The pool's captured cwd is
            // available without borrowing that Agent or falling back to cwd.
            let execution = if let crate::slash::SlashCommand::Diff { path } = &parsed {
                crate::slash_actions::diff_value_at(&project.cwd, path.as_deref())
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
            } else {
                match shared.try_lock() {
                    Ok(mut agent) => {
                        let commit = |session: &crate::session::SessionStore| {
                            pool.commit_resumed_session(&project.project_id, session)
                                .map_err(crate::core::AgentError::InvalidTurn)
                        };
                        match &parsed {
                            crate::slash::SlashCommand::Session {
                                action: crate::slash::SessionAction::Open { path },
                            } => open_session_path_with_commit(&mut agent, path, commit)
                                .map(SlashExecution::Response)
                                .map_err(|message| SlashDispatchError {
                                    code: "session_open_failed",
                                    message,
                                }),
                            crate::slash::SlashCommand::Session {
                                action: crate::slash::SessionAction::ResumeLast,
                            } => resume_last_session_view_with_commit(&mut agent, commit)
                                .map(SlashExecution::Response)
                                .map_err(|message| SlashDispatchError {
                                    code: "session_resume_failed",
                                    message,
                                }),
                            _ => execute_headless_slash(Some(&mut agent), parsed),
                        }
                    }
                    Err(_) => execute_headless_slash(None, parsed),
                }
            };
            match execution {
                Ok(SlashExecution::Response(data)) => {
                    let response =
                        slash_execution_response(id.clone(), command_name, data, request_version);
                    if session_open && response.success {
                        request_to_job.clear();
                        let agent = shared.lock().map_err(|_| event_mailbox_headless_error())?;
                        pool.refresh_owner_control(&project.project_id, &agent);
                        replay.emission_project = pool.context(&project.project_id).cloned();
                        if let Some(id) = &id {
                            replay.request_projects.insert(
                                id.clone(),
                                pool.context(&project.project_id)
                                    .expect("resumed owner")
                                    .clone(),
                            );
                        }
                        replay.reset_for_session(
                            agent.session(),
                            id.as_deref(),
                            *event_sequence,
                        )?;
                        *event_sequence = (*event_sequence).max(replay.next_sequence);
                    }
                    write_cached_response(output, response, replay)?;
                }
                Ok(SlashExecution::Cancel) => {
                    let target = jobs
                        .iter()
                        // `jobs` also retains queued follow-ups. Job IDs are
                        // monotonic, so the smallest live prompt/steer is the
                        // runtime's active request; HashMap iteration order
                        // must never decide which request `/cancel` stops.
                        .filter(|(_, work)| {
                            work.project.project_id == project.project_id
                                && (work.command == "prompt" || work.command == "steer")
                        })
                        .min_by_key(|(job_id, _)| job_id.get())
                        .map(|(job_id, _)| *job_id);
                    if let Some(target) = target {
                        match runner.try_cancel(target) {
                            Ok(()) => {
                                if let Some(approval) = approval {
                                    approval.emergency_cancel();
                                }
                                let _ = cancel_pending_steers_for_job(
                                    pending_steers,
                                    target,
                                    output,
                                    replay,
                                )?;
                                write_cached_response(
                                    output,
                                    StdioResponse::success(
                                        id,
                                        command_name,
                                        Some(json!({"cancel_requested": true})),
                                    )
                                    .for_version(request_version),
                                    replay,
                                )?
                            }
                            Err(error) => {
                                let (code, message) = runtime_error_details(error);
                                write_retryable_response(
                                    output,
                                    StdioResponse::error_with_code(id, command_name, code, message)
                                        .for_version(request_version),
                                    replay,
                                )?
                            }
                        }
                    } else {
                        write_cached_versioned_response(
                            output,
                            StdioResponse::error_with_code(
                                id,
                                command_name,
                                "unknown_request",
                                "no active request to cancel",
                            ),
                            request_version,
                            replay,
                        )?;
                    }
                }
                Ok(SlashExecution::Exit) => {
                    // The shutdown acknowledgement is emitted after the
                    // outer loop has drained admitted work. Emitting it here
                    // would let a client close the pipe before the prompt's
                    // terminal response arrives.
                    pending_shutdown.replace((id, command_name.to_owned(), request_version));
                    *stopping = true;
                }
                Err(error) => {
                    let response =
                        StdioResponse::error_with_code(id, command_name, error.code, error.message)
                            .for_version(request_version);
                    if error.code == "agent_busy" {
                        write_retryable_response(output, response, replay)?;
                    } else {
                        write_cached_response(output, response, replay)?;
                    }
                }
            }
        }
        Command::Resources { path } => {
            match collect_resource_snapshot_at(path.as_deref(), Path::new(&project.cwd)) {
                Ok(snapshot) => write_cached_versioned_response(
                    output,
                    StdioResponse::success(id, name, Some(serialized_resource_snapshot(snapshot)?)),
                    request_version,
                    replay,
                )?,
                Err(error) => write_cached_versioned_response(
                    output,
                    StdioResponse::error_with_code(id, name, "resource_error", error.to_string()),
                    request_version,
                    replay,
                )?,
            }
        }
        Command::Prompt {
            text,
            mode,
            expected_turn_id,
            attachments,
        } => {
            if request_in_flight(id.as_deref(), request_to_job, pending_steers) {
                write_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "duplicate_request_in_flight",
                        "request ID is already in flight",
                    )
                    .for_version(request_version),
                )?;
                return Ok(());
            }
            // Decide `mode` and `expected_turn_id` at admission against the
            // host's own view of this project's turn work. Deferring the
            // check to `Agent::submit` would queue a `start_if_idle` behind
            // the busy turn and then start it once idle, which is exactly
            // what the caller asked not to happen.
            let active = active_turn_job(jobs, project)?;
            let busy = active.is_some()
                || pending_steers
                    .iter()
                    .any(|pending| pending.project.project_id == project.project_id);
            if mode == crate::protocol::TurnMode::StartIfIdle && busy {
                write_retryable_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "not_idle",
                        "start_if_idle was refused because a turn is active",
                    )
                    .for_version(request_version),
                    replay,
                )?;
                return Ok(());
            }
            if let (Some(expected), Some((_, Some(active_turn_id)))) =
                (expected_turn_id.as_deref(), active.as_ref())
                && expected != active_turn_id
            {
                write_retryable_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "expected_turn_mismatch",
                        "expected turn does not match the active request",
                    )
                    .for_version(request_version),
                    replay,
                )?;
                return Ok(());
            }
            if mode == crate::protocol::TurnMode::Steer
                && attachments.is_empty()
                && let Some((job_id, active_turn_id)) = active
            {
                // An explicit steer while a turn runs takes the same
                // cancel-and-reissue path as the `steer` command instead of
                // queueing behind the turn it was meant to redirect.
                enqueue_pending_steer(
                    pending_steers,
                    PendingSteer {
                        owner: Arc::clone(shared),
                        project: project.clone(),
                        id,
                        command: "prompt",
                        version: request_version,
                        text,
                        expected_turn_id,
                        target_job: job_id,
                        cancel_sent: false,
                        superseded_turn_id: active_turn_id,
                    },
                    output,
                    replay,
                )?;
                return Ok(());
            }
            let request = TurnInputRequest {
                message: text,
                expected_turn_id,
                mode,
                attachments,
            };
            let (request, events, started_turn_id) = AsyncRequest::new(request);
            let job_id = match runner.try_submit(request.with_owner(shared, project)) {
                Ok(job_id) => job_id,
                Err(error) => {
                    write_runtime_rejection(
                        output,
                        id,
                        name.as_str(),
                        error,
                        request_version,
                        replay,
                    )?;
                    return Ok(());
                }
            };
            jobs.insert(
                job_id,
                AsyncWork {
                    project: project.clone(),
                    id: id.clone(),
                    command: "prompt",
                    version: request_version,
                    events,
                    turn_id: started_turn_id,
                },
            );
            if let Some(request_id) = id.clone() {
                request_to_job.insert(request_id, job_id);
            }
        }
        Command::Steer {
            text,
            expected_turn_id,
        } => {
            if request_in_flight(id.as_deref(), request_to_job, pending_steers) {
                write_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "duplicate_request_in_flight",
                        "request ID is already in flight",
                    )
                    .for_version(request_version),
                )?;
                return Ok(());
            }
            let active = active_turn_job(jobs, project)?;
            if let Some((job_id, active_turn_id)) = active {
                if expected_turn_id.as_deref().is_some_and(|expected| {
                    active_turn_id
                        .as_deref()
                        .is_some_and(|active| expected != active)
                }) {
                    write_retryable_response(
                        output,
                        StdioResponse::error_with_code(
                            id,
                            name,
                            "expected_turn_mismatch",
                            "expected turn does not match the active request",
                        )
                        .for_version(request_version),
                        replay,
                    )?;
                    return Ok(());
                }
                // Defer cancellation and reissue until the original worker
                // has published its turn ID.  This closes the admission
                // race between `RuntimeEvent::Started` and `Agent::submit`.
                enqueue_pending_steer(
                    pending_steers,
                    PendingSteer {
                        owner: Arc::clone(shared),
                        project: project.clone(),
                        id,
                        command: "steer",
                        version: request_version,
                        text,
                        expected_turn_id,
                        target_job: job_id,
                        cancel_sent: false,
                        superseded_turn_id: active_turn_id,
                    },
                    output,
                    replay,
                )?;
                return Ok(());
            }
            {
                let request = TurnInputRequest {
                    message: text,
                    expected_turn_id,
                    mode: crate::protocol::TurnMode::Steer,
                    attachments: Vec::new(),
                };
                let (request, events, started_turn_id) = AsyncRequest::new(request);
                let job_id = match runner.try_submit(request.with_owner(shared, project)) {
                    Ok(job_id) => job_id,
                    Err(error) => {
                        write_runtime_rejection(
                            output,
                            id,
                            name.as_str(),
                            error,
                            request_version,
                            replay,
                        )?;
                        return Ok(());
                    }
                };
                jobs.insert(
                    job_id,
                    AsyncWork {
                        project: project.clone(),
                        id: id.clone(),
                        command: "steer",
                        version: request_version,
                        events,
                        turn_id: started_turn_id,
                    },
                );
                if let Some(request_id) = id {
                    request_to_job.insert(request_id, job_id);
                }
            }
        }
        Command::Cancel { target_id } => {
            let foreign = request_to_job
                .get(&target_id)
                .and_then(|id| jobs.get(id))
                .is_some_and(|work| work.project.project_id != project.project_id)
                || pending_steers.iter().any(|work| {
                    work.id.as_deref() == Some(target_id.as_str())
                        && work.project.project_id != project.project_id
                });
            if foreign {
                write_cached_versioned_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "project_mismatch",
                        "target request belongs to another project",
                    ),
                    request_version,
                    replay,
                )?;
                return Ok(());
            }

            if cancel_pending_steer_by_id(pending_steers, &target_id, output, replay)? {
                write_cached_versioned_response(
                    output,
                    StdioResponse::success(
                        id,
                        name,
                        Some(json!({
                            "target_id": target_id,
                            "cancel_requested": true,
                            "deferred": true,
                        })),
                    ),
                    request_version,
                    replay,
                )?;
                return Ok(());
            }
            let Some(job_id) = request_to_job.get(&target_id).copied() else {
                write_cached_versioned_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "unknown_request",
                        "target request is not running",
                    ),
                    request_version,
                    replay,
                )?;
                return Ok(());
            };
            match runner.try_cancel(job_id) {
                Ok(()) => {
                    let _ = cancel_pending_steers_for_job(pending_steers, job_id, output, replay)?;
                    write_cached_versioned_response(
                        output,
                        StdioResponse::success(
                            id.clone(),
                            name,
                            Some(json!({ "target_id": target_id, "cancel_requested": true })),
                        ),
                        request_version,
                        replay,
                    )?
                }
                Err(error) => {
                    write_runtime_rejection(
                        output,
                        id,
                        name.as_str(),
                        error,
                        request_version,
                        replay,
                    )?;
                }
            }
        }
        Command::Checkpoint(ref request) => match shared.try_lock() {
            Ok(agent) => write_cached_versioned_response(
                output,
                checkpoint_response(&agent, request, id, name, replay)?,
                request_version,
                replay,
            )?,
            Err(_) => write_retryable_response(
                output,
                StdioResponse::error_with_code(
                    id,
                    name,
                    "agent_busy",
                    "checkpoint inspection requires the session owner",
                )
                .for_version(request_version),
                replay,
            )?,
        },
        Command::Mailbox(ref request) => match shared.try_lock() {
            Ok(mut agent) => write_cached_versioned_response(
                output,
                mailbox_response(&mut agent, request, id, name),
                request_version,
                replay,
            )?,
            Err(_) => write_retryable_response(
                output,
                StdioResponse::error_with_code(
                    id,
                    name,
                    "agent_busy",
                    "mailbox command requires the session owner",
                )
                .for_version(request_version),
                replay,
            )?,
        },
        Command::UserShell(_) => {
            let input = match command {
                Command::UserShell(request) => request.input,
                _ => unreachable!(),
            };
            if request_in_flight(id.as_deref(), request_to_job, pending_steers) {
                write_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "duplicate_request_in_flight",
                        "request ID is already in flight",
                    )
                    .for_version(request_version),
                )?;
                return Ok(());
            }
            let (request, events, started_turn_id) = AsyncRequest::user_shell(input);
            let job_id = match runner.try_submit(request.with_owner(shared, project)) {
                Ok(job_id) => job_id,
                Err(error) => {
                    write_runtime_rejection(
                        output,
                        id,
                        name.as_str(),
                        error,
                        request_version,
                        replay,
                    )?;
                    return Ok(());
                }
            };
            jobs.insert(
                job_id,
                AsyncWork {
                    project: project.clone(),
                    id: id.clone(),
                    command: "user_shell",
                    version: request_version,
                    events,
                    turn_id: started_turn_id,
                },
            );
            if let Some(request_id) = id {
                request_to_job.insert(request_id, job_id);
            }
        }
        Command::Status => match shared.try_lock() {
            Ok(agent) => write_cached_versioned_response(
                output,
                StdioResponse::success(id, name, Some(serialized_agent_snapshot(&agent)?)),
                request_version,
                replay,
            )?,
            Err(_) => write_cached_versioned_response(
                output,
                StdioResponse::success(
                    id,
                    name,
                    Some(json!({
                        "phase": "running",
                        "busy": true,
                        "capabilities": crate::protocol::CAPABILITIES,
                    })),
                ),
                request_version,
                replay,
            )?,
        },
        Command::Shutdown => {
            if let Some(approval) = approval {
                approval.emergency_cancel();
            }
            // Shutdown is an explicit cancellation boundary. Report that the
            // close was accepted; the outer loop then drains every admitted
            // job to a terminal response before the process exits.
            // Keep the acknowledgement until `RuntimeEvent::Closed` so a
            // client can safely treat it as proof that all prior requests
            // have reached their terminal response.
            pending_shutdown.replace((id, name, request_version));
            *stopping = true;
        }
        Command::Approve {
            approval_id,
            decision,
            remember,
            digest,
            message,
        } => {
            let Some(approval) = approval else {
                write_cached_versioned_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "approval_unavailable",
                        "no approval coordinator is configured",
                    ),
                    request_version,
                    replay,
                )?;
                return Ok(());
            };
            if let Some(expected_digest) = digest.as_deref()
                && let Ok(summaries) = approval.pending_summaries(16)
                && let Some(pending) = summaries.iter().find(|s| s.request_id == approval_id)
                && pending.digest != expected_digest
            {
                write_cached_versioned_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "stale_approval_digest",
                        format!(
                            "approval digest mismatch for {approval_id}: expected {}, got {expected_digest}",
                            pending.digest
                        ),
                    ),
                    request_version,
                    replay,
                )?;
                return Ok(());
            }
            match approval.respond_with_request(crate::approval::ApprovalResponse {
                request_id: approval_id.clone(),
                decision,
                remember,
                message,
            }) {
                Ok(request) => write_cached_versioned_response(
                    output,
                    StdioResponse::success(
                        id,
                        name,
                        Some(
                            json!({"approval_id": approval_id, "accepted": true, "policy_digest": request.policy_digest, "lease_id": request.lease_id}),
                        ),
                    ),
                    request_version,
                    replay,
                )?,
                Err(error) => write_cached_versioned_response(
                    output,
                    StdioResponse::error_with_code(id, name, "approval_error", error.to_string()),
                    request_version,
                    replay,
                )?,
            }
        }
        Command::Resume {
            path: None,
            from_sequence: Some(from_sequence),
        } => {
            let report = replay.replay_from(from_sequence, output)?;
            let response = replay.project_response(
                StdioResponse::success(
                    id.clone(),
                    name,
                    Some(json!({
                        "from_sequence": from_sequence,
                        "replayed": report.replayed,
                        "replay_gap": report.gap,
                        "first_available_sequence": report.first_available,
                        "last_available_sequence": report.last_available,
                        "next_sequence": *event_sequence,
                    })),
                )
                .for_version(request_version),
            );
            write_response(output, response)?;
            // Resume is a read operation whose observable result includes
            // the event suffix written above. Do not cache only its summary
            // line: an identical retry must be able to request the suffix
            // again rather than receiving a misleading response-only replay.
            replay.release(id.as_deref())?;
        }
        Command::Resume {
            path: Some(path),
            from_sequence: None,
        } => {
            if !jobs.is_empty() || !pending_steers.is_empty() {
                write_retryable_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "agent_busy",
                        "session cannot be switched while a turn is running",
                    )
                    .for_version(request_version),
                    replay,
                )?;
                return Ok(());
            }
            let Some(mut agent) = shared.try_lock().ok() else {
                write_retryable_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "agent_busy",
                        "session cannot be switched while the agent is busy",
                    )
                    .for_version(request_version),
                    replay,
                )?;
                return Ok(());
            };
            let path = match validate_existing_session_path(&path) {
                Ok(path) => path,
                Err(message) => {
                    write_cached_versioned_response(
                        output,
                        StdioResponse::error_with_code(id, name, "session_path_denied", message)
                            .for_version(request_version),
                        request_version,
                        replay,
                    )?;
                    return Ok(());
                }
            };
            match agent.resume_session_with_commit(path, |session| {
                pool.commit_resumed_session(&project.project_id, session)
                    .map_err(crate::core::AgentError::InvalidTurn)
            }) {
                Ok(()) => {
                    agent.take_events();
                    pool.refresh_owner_control(&project.project_id, &agent);
                    replay.emission_project = Some(pool.active_context().clone());
                    if let Some(id) = &id {
                        replay
                            .request_projects
                            .insert(id.clone(), pool.active_context().clone());
                    }
                    request_to_job.clear();
                    replay.reset_for_session(agent.session(), id.as_deref(), *event_sequence)?;
                    *event_sequence = (*event_sequence).max(replay.next_sequence);
                    write_cached_versioned_response(
                        output,
                        StdioResponse::success(id, name, Some(serialized_agent_snapshot(&agent)?)),
                        request_version,
                        replay,
                    )?;
                }
                Err(error) => write_cached_versioned_response(
                    output,
                    StdioResponse::error_with_code(id, name, error.code(), error.to_string()),
                    request_version,
                    replay,
                )?,
            }
        }
        Command::HostControl { kind, payload } => {
            super::dispatch_host::dispatch_host_control(
                &kind,
                payload,
                id,
                request_version,
                shared,
                host,
                output,
                replay,
            )?;
        }
        other @ (Command::Connection(_) | Command::Handoff { .. } | Command::Resume { .. }) => {
            match shared.try_lock() {
                Ok(mut agent) => {
                    handle_command(
                        &mut agent,
                        id,
                        other,
                        output,
                        event_sequence,
                        replay,
                        request_version,
                    )?;
                }
                Err(_) => write_retryable_response(
                    output,
                    StdioResponse::error_with_code(
                        id,
                        name,
                        "agent_busy",
                        "command cannot run while a turn owns the session",
                    )
                    .for_version(request_version),
                    replay,
                )?,
            }
        }
    }
    Ok(())
}
