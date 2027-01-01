//! Asynchronous stdio event loop, stdin reader thread, runtime event handling, and steer promotion.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{self, Write},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use serde_json::json;

use super::dispatch::process_async_line;
use super::event_buffer::{
    AsyncProcessResult, AsyncRequest, AsyncTurn, AsyncWork, PendingSteer, drain_approval_events,
    drain_job_mailbox, drain_provider_events, enqueue_pending_steer, event_mailbox_agent_error,
    event_mailbox_backend_error, event_mailbox_headless_error, host_generation,
    next_reader_message, wake_host, write_cached_response, write_response,
    write_runtime_lifecycle_event,
};
use super::replay::ReplayState;
use super::{
    CLOSE_HOOK_DEADLINE, Frame, HeadlessError, HeadlessOptions, SHUTDOWN_GRACE, read_frame,
    termination_requested,
};
use crate::{
    backend::ProviderEvent,
    core::{Agent, AgentError, ProcessResult, TurnInputRequest},
    project_workspace::{ProjectContext, ProjectOwnerPool},
    protocol::{Command, StdioResponse},
    session::unix_time_ms,
};

/// The oldest prompt/steer job of `project` (the one currently owning the
/// turn) and its published turn ID, if the worker has submitted it yet.
pub(super) fn active_turn_job(
    jobs: &HashMap<crate::runtime::JobId, AsyncWork>,
    project: &ProjectContext,
) -> Result<Option<(crate::runtime::JobId, Option<String>)>, HeadlessError> {
    let Some((job_id, work)) = jobs
        .iter()
        .filter(|(_, work)| {
            work.project.project_id == project.project_id
                && (work.command == "prompt" || work.command == "steer")
        })
        .min_by_key(|(job_id, _)| job_id.get())
    else {
        return Ok(None);
    };
    let turn_id = work
        .turn_id
        .lock()
        .map_err(|_| event_mailbox_headless_error())?
        .clone();
    Ok(Some((*job_id, turn_id)))
}

pub(super) fn request_in_flight(
    id: Option<&str>,
    request_to_job: &HashMap<String, crate::runtime::JobId>,
    pending_steers: &VecDeque<PendingSteer>,
) -> bool {
    let Some(id) = id else {
        return false;
    };
    request_to_job.contains_key(id)
        || pending_steers
            .iter()
            .any(|pending| pending.id.as_deref() == Some(id))
}

pub(super) fn cancel_pending_steers_for_job<W: Write>(
    pending_steers: &mut VecDeque<PendingSteer>,
    target_job: crate::runtime::JobId,
    output: &mut W,
    replay: &mut ReplayState,
) -> Result<usize, HeadlessError> {
    let mut retained = VecDeque::with_capacity(pending_steers.len());
    let mut cancelled = 0;
    while let Some(pending) = pending_steers.pop_front() {
        if pending.target_job == target_job {
            replay.emission_project = Some(pending.project.clone());
            write_cached_versioned_response(
                output,
                StdioResponse::error_with_code(
                    pending.id,
                    pending.command,
                    "request_cancelled",
                    "deferred steer was cancelled before reissue",
                ),
                pending.version,
                replay,
            )?;
            cancelled += 1;
        } else {
            retained.push_back(pending);
        }
    }
    *pending_steers = retained;
    Ok(cancelled)
}

pub(super) fn cancel_pending_steer_by_id<W: Write>(
    pending_steers: &mut VecDeque<PendingSteer>,
    target_id: &str,
    output: &mut W,
    replay: &mut ReplayState,
) -> Result<bool, HeadlessError> {
    let Some(index) = pending_steers
        .iter()
        .position(|pending| pending.id.as_deref() == Some(target_id))
    else {
        return Ok(false);
    };
    let Some(pending) = pending_steers.remove(index) else {
        return Ok(false);
    };
    replay.emission_project = Some(pending.project.clone());
    write_cached_versioned_response(
        output,
        StdioResponse::error_with_code(
            pending.id,
            pending.command,
            "request_cancelled",
            "deferred steer was cancelled before reissue",
        ),
        pending.version,
        replay,
    )?;
    Ok(true)
}

pub(super) fn runtime_error_details(
    reason: crate::runtime::SubmitError,
) -> (&'static str, &'static str) {
    match reason {
        crate::runtime::SubmitError::QueueFull => (
            "runtime_queue_full",
            "runtime rejected the request because its command queue is full",
        ),
        crate::runtime::SubmitError::Closed => (
            "runtime_closed",
            "runtime rejected the request because it is closed",
        ),
        crate::runtime::SubmitError::SpawnFailed => (
            "runtime_spawn_failed",
            "runtime could not start a job thread; retry",
        ),
    }
}

pub(super) fn write_runtime_rejection<W: Write>(
    output: &mut W,
    id: Option<String>,
    command: &str,
    reason: crate::runtime::SubmitError,
    version: u16,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    let (code, message) = runtime_error_details(reason);
    let response =
        StdioResponse::error_with_code(id.clone(), command, code, message).for_version(version);
    if reason == crate::runtime::SubmitError::QueueFull {
        // Queue pressure is retryable. Do not turn a transient admission
        // failure into a cached terminal result for this request ID.
        let response = replay.project_response(response);
        replay.release(id.as_deref())?;
        write_response(output, response)
    } else {
        write_cached_response(output, response, replay)
    }
}

/// Emit a retryable control-plane failure and release the request ID
/// reservation made before dispatch. A caller may safely retry the same ID
/// after the transient condition clears.
pub(super) fn write_retryable_response<W: Write>(
    output: &mut W,
    response: StdioResponse,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    let response = replay.project_response(response);
    replay.release(response.id.as_deref())?;
    write_response(output, response)
}

pub(super) fn write_cached_versioned_response<W: Write>(
    output: &mut W,
    response: StdioResponse,
    version: u16,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    write_cached_response(output, response.for_version(version), replay)
}

pub(super) enum ReaderMessage {
    Line(String),
    TooLong,
    InvalidUtf8,
    Eof,
    Error(io::Error),
}

pub(super) fn run_async_stdio<R: io::Read + Send + 'static, W: Write>(
    agent: Agent,
    input: R,
    mut output: W,
    options: HeadlessOptions,
) -> Result<(), HeadlessError> {
    let root_owner = Arc::new(Mutex::new(agent));
    let mut pool = ProjectOwnerPool::new(Arc::clone(&root_owner)).map_err(io::Error::other)?;
    pool.restore_checkpoint().map_err(io::Error::other)?;
    let mut shared = pool.active();
    let mut host = super::dispatch_host::HostControlPlane::new(options.max_resident_sessions);
    let mut replay = {
        let mut agent = shared.lock().map_err(|_| event_mailbox_headless_error())?;
        host.attach_to_agent(&mut agent, &shared);
        let mut replay = match ReplayState::open(agent.session()) {
            Ok(replay) => replay,
            Err(HeadlessError::Session(crate::session::SessionError::Locked)) => {
                // Tell the client why the transport ends before any request
                // is read, using the stable machine-readable code.
                let error = crate::session::SessionError::Locked;
                write_response(
                    &mut output,
                    StdioResponse::error_with_code(None, "stdio", error.code(), error.to_string())
                        .for_version(crate::protocol::PROTOCOL_VERSION),
                )?;
                return Err(error.into());
            }
            Err(error) => return Err(error),
        };
        replay.event_format = options.event_format;
        let workspace = fs::canonicalize(&agent.session().header().cwd)?;
        agent.register_live_owner(
            replay.owner_epoch,
            workspace.display().to_string(),
            unix_time_ms(),
        )?;
        replay
    };
    let mut event_sequence = replay.next_sequence;
    crate::runtime::set_event_hook(wake_host);
    let (line_tx, line_rx) = mpsc::sync_channel::<ReaderMessage>(32);
    thread::Builder::new()
        .name("zenpi-stdin-reader".into())
        .spawn(move || {
            let mut reader = io::BufReader::new(input);
            let mut frame = Vec::new();
            loop {
                match read_frame(&mut reader, &mut frame) {
                    Ok(Frame::Eof) => {
                        let _ = line_tx.send(ReaderMessage::Eof);
                        wake_host();
                        break;
                    }
                    Ok(Frame::TooLong) => {
                        frame.clear();
                        frame.shrink_to(0);
                        if line_tx.send(ReaderMessage::TooLong).is_err() {
                            break;
                        }
                        wake_host();
                    }
                    Ok(Frame::Data) => {
                        let message = match std::str::from_utf8(&frame) {
                            Ok(value) => ReaderMessage::Line(value.to_owned()),
                            Err(_) => ReaderMessage::InvalidUtf8,
                        };
                        frame.clear();
                        frame.shrink_to(0);
                        if line_tx.send(message).is_err() {
                            break;
                        }
                        wake_host();
                    }
                    Err(error) => {
                        let _ = line_tx.send(ReaderMessage::Error(error));
                        wake_host();
                        break;
                    }
                }
            }
        })
        .map_err(|error| HeadlessError::Io(io::Error::other(error)))?;

    let mut approval = shared
        .lock()
        .ok()
        .and_then(|agent| agent.approval_coordinator());
    let worker_state = Arc::clone(&shared);
    let runner = crate::runtime::BackgroundRunner::spawn(
        move |request: AsyncRequest, token| -> Result<AsyncProcessResult, AgentError> {
            if token.is_cancelled() {
                return Err(AgentError::Backend(crate::backend::BackendError::Cancelled));
            }
            let mut agent = request
                .owner
                .as_ref()
                .unwrap_or(&worker_state)
                .lock()
                .map_err(|_| AgentError::InvalidTurn("agent lock poisoned".into()))?;
            if request
                .expected_session
                .as_deref()
                .is_some_and(|id| id != agent.session().session_id())
            {
                return Err(AgentError::InvalidTurn(
                    "request belongs to an old session".into(),
                ));
            }
            let events = Arc::clone(&request.events);
            let started_turn_id = Arc::clone(&request.started_turn_id);
            let mut sink = |event: ProviderEvent| {
                let mut pending = events.lock().map_err(|_| event_mailbox_backend_error())?;
                pending.push_provider(event);
                Ok(())
            };
            // Keep the agent lock until its events are copied into this
            // request's buffer.  A queued replacement may start before the
            // host consumes the previous runtime completion; draining the
            // global agent queue later would mis-correlate those events.
            let tool_events = Arc::clone(&events);
            let tool_sink = Arc::new(move |event| {
                if let Ok(mut pending) = tool_events.lock() {
                    pending.push_agent(event);
                }
            });
            let result = agent.with_live_tool_events(
                tool_sink,
                |agent| -> Result<AsyncProcessResult, AgentError> {
                    match request.turn {
                        AsyncTurn::NewSession(plan) => {
                            let result = plan.execute(agent, &|| token.is_cancelled());
                            if matches!(
                                &result,
                                Err(AgentError::Session(
                                    crate::session::SessionError::CandidateRetained(_)
                                ))
                            ) {
                                token.mark_completed();
                            }
                            Ok(AsyncProcessResult::NewSession(result?))
                        }
                        AsyncTurn::ToolOutput(request) => Ok(AsyncProcessResult::ResourceControl(
                            agent
                                .tool_output_control(request, &|| token.is_cancelled())
                                .map_err(|e| {
                                    AgentError::InvalidTurn(format!("{}: {e}", e.code()))
                                })?,
                        )),
                        AsyncTurn::Tree(request) => Ok(AsyncProcessResult::ResourceControl(
                            agent.tree_request(request, &|| token.is_cancelled())?,
                        )),
                        AsyncTurn::ResourceControl(input) => {
                            let value = crate::slash_actions::resource_control_value(
                                agent,
                                &input,
                                || token.is_cancelled(),
                            )?
                            .ok_or_else(|| {
                                AgentError::InvalidTurn("unknown resource control".into())
                            })?;
                            Ok(AsyncProcessResult::ResourceControl(value))
                        }
                        AsyncTurn::Standard(request) => {
                            let submission =
                                agent.submit_with_cancel(request, || token.is_cancelled())?;
                            let mut active = started_turn_id
                                .lock()
                                .map_err(|_| event_mailbox_agent_error())?;
                            *active = submission.turn_id().map(str::to_owned);
                            drop(active);
                            {
                                let mut pending =
                                    events.lock().map_err(|_| event_mailbox_agent_error())?;
                                for event in agent.take_events() {
                                    pending.push_agent(event);
                                }
                            }
                            let assistant = if submission.accepted() {
                                agent.run_active_turn_cancelable_with_events(
                                    || token.is_cancelled(),
                                    &mut sink,
                                )?
                            } else {
                                None
                            };
                            Ok(AsyncProcessResult::Turn(ProcessResult {
                                submission,
                                assistant,
                                #[cfg(feature = "remote")]
                                worker_history_evidence: None,
                            }))
                        }
                        AsyncTurn::Reissue {
                            message,
                            superseded_turn_id,
                        } => {
                            let submission = agent.start_steer_reissue_with_cancel(
                                message,
                                &superseded_turn_id,
                                || token.is_cancelled(),
                            )?;
                            let mut active = started_turn_id
                                .lock()
                                .map_err(|_| event_mailbox_agent_error())?;
                            *active = submission.turn_id().map(str::to_owned);
                            drop(active);
                            {
                                let mut pending =
                                    events.lock().map_err(|_| event_mailbox_agent_error())?;
                                for event in agent.take_events() {
                                    pending.push_agent(event);
                                }
                            }
                            let assistant = agent.run_active_turn_cancelable_with_events(
                                || token.is_cancelled(),
                                &mut sink,
                            )?;
                            Ok(AsyncProcessResult::Turn(ProcessResult {
                                submission,
                                assistant,
                                #[cfg(feature = "remote")]
                                worker_history_evidence: None,
                            }))
                        }
                        AsyncTurn::UserShell(input) => {
                            let result = agent
                                .run_user_shell_with_cancel(&input, || token.is_cancelled())?;
                            Ok(AsyncProcessResult::UserShell(result))
                        }
                    }
                },
            );
            {
                let mut pending = events.lock().map_err(|_| event_mailbox_agent_error())?;
                for event in agent.take_events() {
                    pending.push_agent(event);
                }
            }
            let result = result?;
            // `Agent::run_active_turn_cancelable_with_events` has already
            // crossed its durable completion boundary when it returns a
            // successful ProcessResult. Publish that boundary before handing
            // control back to the runtime: a late steer/shutdown may race
            // this tiny gap, but must not relabel a persisted answer as a
            // cancellation (or leave the journal and wire result divergent).
            token.mark_completed();
            Ok(result)
        },
        crate::runtime::RuntimeConfig::default(),
    );
    let mut jobs: HashMap<crate::runtime::JobId, AsyncWork> = HashMap::new();
    let mut request_to_job: HashMap<String, crate::runtime::JobId> = HashMap::new();
    let mut pending_steers = VecDeque::new();
    let mut pending_inputs = Vec::new();
    let mut input_port = shared
        .lock()
        .map_err(|_| event_mailbox_agent_error())?
        .input_port();
    let mut access: HashMap<String, _> = HashMap::new();
    let mut stopping = false;
    let mut explicit_shutdown = false;
    let mut stopping_since: Option<Instant> = None;
    let mut shutdown_sent = false;
    let mut pending_shutdown: Option<(Option<String>, String, u16)> = None;
    let mut had_active_jobs = false;
    // An explicit shutdown (request or SIGTERM) cancels after a short grace;
    // EOF lets admitted work finish, bounded by the configured drain.
    let drain_deadline = |explicit: bool| {
        if explicit {
            SHUTDOWN_GRACE
        } else {
            options.eof_drain
        }
    };
    let loop_result = (|| -> Result<(), HeadlessError> {
        loop {
            // Read before draining so a wake that lands mid-drain is not lost.
            let seen_wake = host_generation();
            if termination_requested() && !explicit_shutdown && !shutdown_sent {
                // SIGTERM is an implicit `shutdown`: stop reading input,
                // cancel unanswerable approvals, give admitted work the
                // shutdown grace, then acknowledge once the runtime closed.
                // An EOF drain already in progress is upgraded to it.
                stopping = true;
                explicit_shutdown = true;
                pending_shutdown.get_or_insert_with(|| {
                    (None, "shutdown".into(), crate::protocol::PROTOCOL_VERSION)
                });
                stopping_since = Some(Instant::now());
            }
            shared = pool.active();
            access.retain(|id, _| pool.context(id).is_some());
            for (id, owner) in pool.owner_handles() {
                if let Ok(mut agent) = owner.try_lock() {
                    let now = unix_time_ms();
                    if !agent.heartbeat_live_owner(replay.owner_epoch, now) {
                        let cwd = pool
                            .context(&id)
                            .ok_or_else(|| io::Error::other("missing project context"))?
                            .cwd
                            .clone();
                        agent.register_live_owner(replay.owner_epoch, cwd, now)?;
                    }
                    pool.refresh_owner_context(&id, &agent);
                }
            }
            // Control handles are published when an owner is created, so a busy
            // owner stays answerable: taking its execution lock is not a
            // precondition for draining or answering its approval requests.
            for (id, control) in pool.control_handles() {
                access.insert(id, (control.input_port, control.approval));
            }
            let project = pool.active_context().clone();
            if let Some((port, coordinator)) = access.get(&project.project_id) {
                input_port = port.clone();
                approval = coordinator.clone();
            }
            drain_input_responses(&mut pending_inputs, &mut output, &mut replay)?;
            host.drain_outbound(&mut output, &mut event_sequence, &mut replay)?;
            drain_provider_events(&mut jobs, &mut output, &mut event_sequence, &mut replay)?;
            for (id, (_, coordinator)) in &access {
                if let Some(context) = pool.context(id) {
                    replay.emission_project = Some(context.clone());
                    drain_approval_events(
                        coordinator.as_ref(),
                        &jobs,
                        &mut output,
                        &mut event_sequence,
                        &mut replay,
                    )?;
                }
            }
            // EOF is the normal one-shot drain boundary, but there is no
            // client left to answer a side-effect approval. Fail closed and
            // wake the worker instead of hanging the pipeline forever. The
            // core turns the denial into a durable tool result and may still
            // let the provider return a useful final explanation.
            if stopping {
                host.shutdown_all(if explicit_shutdown { "shutdown" } else { "eof" });
                for (_, coordinator) in access.values() {
                    if let Some(coordinator) = coordinator {
                        let cancelled_ids = if explicit_shutdown {
                            let ids = coordinator.cancel_all_with_ids();
                            coordinator.emergency_cancel();
                            ids
                        } else {
                            coordinator.cancel_all_with_ids()
                        };
                        if !cancelled_ids.is_empty() {
                            let ev = crate::core::AgentEvent::ApprovalCancelled {
                                request_ids: cancelled_ids,
                                reason: if explicit_shutdown {
                                    "shutdown".into()
                                } else {
                                    "eof".into()
                                },
                            };
                            let current = event_sequence;
                            event_sequence = event_sequence.saturating_add(1);
                            if let Ok(val) = serde_json::to_value(&ev) {
                                let env =
                                    crate::protocol::StdioEvent::new(current, None, None, val);
                                if let Ok(line) = crate::protocol::encode_line(&env) {
                                    let _ = output.write_all(line.as_bytes());
                                    let _ = output.flush();
                                }
                            }
                        }
                    }
                }
            }
            while let Ok(event) = runner.try_next_event() {
                drain_input_responses(&mut pending_inputs, &mut output, &mut replay)?;
                if handle_runtime_event(
                    event,
                    &mut jobs,
                    &mut request_to_job,
                    &mut output,
                    &mut event_sequence,
                    &mut replay,
                    &mut pool,
                    &mut pending_steers,
                    &mut pending_inputs,
                    &mut pending_shutdown,
                    stopping,
                    shutdown_sent,
                )? {
                    return Ok(());
                }
            }
            // A shutdown request is a stop boundary for *new* input, but a
            // steer already admitted before that boundary still owns a
            // terminal response. Give it a bounded window to complete its
            // cancel/reissue promotion; once the grace period expires,
            // `promote_pending_steers` reports an explicit runtime_closed
            // error instead of silently dropping it.
            let steer_grace_elapsed = stopping_since
                .is_some_and(|started| started.elapsed() >= drain_deadline(explicit_shutdown));
            if !jobs.is_empty() {
                had_active_jobs = true;
            }
            if jobs.is_empty() && pending_steers.is_empty() && pending_inputs.is_empty() {
                pending_steers.shrink_to(0);
                pending_inputs.shrink_to(0);
                if had_active_jobs {
                    had_active_jobs = false;
                    jobs.shrink_to(0);
                    request_to_job.shrink_to(0);
                    release_idle_allocator_pages();
                }
            }
            promote_pending_steers(
                &runner,
                &mut jobs,
                &mut request_to_job,
                &mut pending_steers,
                &mut output,
                &mut replay,
                stopping && steer_grace_elapsed,
            )?;
            if stopping {
                drain_provider_events(&mut jobs, &mut output, &mut event_sequence, &mut replay)?;
                // Shutdown is the cancellation boundary.  Sending it only
                // after `jobs` became empty would strand an active provider
                // forever: jobs can become empty only after the worker has
                // observed shutdown and emitted their terminal events.
                let grace_elapsed = stopping_since
                    .is_some_and(|started| started.elapsed() >= drain_deadline(explicit_shutdown));
                if !shutdown_sent
                    && ((jobs.is_empty() && pending_steers.is_empty()) || grace_elapsed)
                {
                    match runner.try_shutdown() {
                        Ok(())
                        | Err(
                            crate::runtime::SubmitError::Closed
                            | crate::runtime::SubmitError::SpawnFailed,
                        ) => {
                            shutdown_sent = true;
                        }
                        Err(crate::runtime::SubmitError::QueueFull) => {
                            // Retry after draining one event below; this also
                            // keeps a saturated bounded command/event pair
                            // from deadlocking shutdown.
                        }
                    }
                }
                match runner.recv_timeout(Duration::from_millis(10)) {
                    Ok(event) => {
                        drain_input_responses(&mut pending_inputs, &mut output, &mut replay)?;
                        if handle_runtime_event(
                            event,
                            &mut jobs,
                            &mut request_to_job,
                            &mut output,
                            &mut event_sequence,
                            &mut replay,
                            &mut pool,
                            &mut pending_steers,
                            &mut pending_inputs,
                            &mut pending_shutdown,
                            true,
                            shutdown_sent,
                        )? {
                            return Ok(());
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
                continue;
            }
            match next_reader_message(&line_rx, seen_wake) {
                Ok(ReaderMessage::Line(line)) => {
                    process_async_line(
                        line,
                        &shared,
                        &mut pool,
                        &project,
                        &input_port,
                        &mut pending_inputs,
                        approval.as_ref(),
                        &runner,
                        &mut jobs,
                        &mut request_to_job,
                        &mut pending_steers,
                        &mut pending_shutdown,
                        &mut host,
                        &mut output,
                        &mut event_sequence,
                        &mut replay,
                        &mut stopping,
                    )?;
                    if stopping {
                        explicit_shutdown = pending_shutdown.is_some();
                        stopping_since.get_or_insert_with(Instant::now);
                    }
                    let steer_grace_elapsed = stopping_since.is_some_and(|started| {
                        started.elapsed() >= drain_deadline(explicit_shutdown)
                    });
                    promote_pending_steers(
                        &runner,
                        &mut jobs,
                        &mut request_to_job,
                        &mut pending_steers,
                        &mut output,
                        &mut replay,
                        stopping && steer_grace_elapsed,
                    )?;
                }
                Ok(ReaderMessage::TooLong) => {
                    write_response(
                        &mut output,
                        StdioResponse::error_with_code(
                            None,
                            "invalid",
                            "line_too_long",
                            "input frame exceeds maximum size",
                        ),
                    )?;
                }
                Ok(ReaderMessage::InvalidUtf8) => {
                    write_response(
                        &mut output,
                        StdioResponse::error_with_code(
                            None,
                            "invalid",
                            "invalid_utf8",
                            "input frame is not valid UTF-8",
                        ),
                    )?;
                }
                Ok(ReaderMessage::Eof) => {
                    stopping = true;
                    stopping_since.get_or_insert_with(Instant::now);
                }
                Ok(ReaderMessage::Error(error)) => {
                    let (code, message) = if error.kind() == io::ErrorKind::InvalidData {
                        ("invalid_utf8", "input frame is not valid UTF-8".to_owned())
                    } else {
                        ("io_error", error.to_string())
                    };
                    write_response(
                        &mut output,
                        StdioResponse::error_with_code(None, "stdio", code, message),
                    )?;
                    stopping = true;
                    stopping_since.get_or_insert_with(Instant::now);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    stopping = true;
                    stopping_since.get_or_insert_with(Instant::now);
                }
            }
        }
    })();
    // Every exit path, including a write/read error, must join the runtime.
    // `shutdown_and_join` is deliberately able to drain a saturated event
    // queue and to handle a previously consumed `Closed` event.
    let join_result = runner.shutdown_and_join();
    // Joining the runtime may detach a non-cooperative job which still owns
    // its Agent lock. Release transport ownership without waiting on that
    // lock; finish the Agent's close hooks when the job relinquishes it.
    let close_result = (|| -> Result<(), HeadlessError> {
        if loop_result.is_ok() {
            replay.close()?;
        }
        let deferred = close_async_owners(
            std::iter::once(root_owner)
                .chain(pool.owner_handles().into_iter().map(|(_, owner)| owner)),
            replay.owner_epoch,
        )?;
        // The binary exits as soon as this host returns; wait (bounded) so
        // close hooks of an owner released late by a detached job still run.
        if let Some(done) = deferred
            && done.recv_timeout(CLOSE_HOOK_DEADLINE).is_err()
        {
            eprintln!(
                "zenpi: owner close hooks did not finish within {}s",
                CLOSE_HOOK_DEADLINE.as_secs()
            );
        }
        Ok(())
    })();
    match loop_result {
        Err(error) => {
            let _ = join_result;
            if let Err(close_error) = close_result {
                eprintln!("zenpi: owner cleanup failed after transport error: {close_error}");
            }
            Err(error)
        }
        Ok(()) => {
            join_result
                .map_err(|_| HeadlessError::Io(io::Error::other("runtime worker panicked")))?;
            close_result
        }
    }
}

/// Close every owner now when possible. Owners still locked by a detached job
/// are closed by one cleanup thread; the returned receiver yields once that
/// thread has run their close hooks.
fn close_async_owners(
    owners: impl IntoIterator<Item = Arc<Mutex<Agent>>>,
    owner_epoch: u64,
) -> Result<Option<mpsc::Receiver<()>>, HeadlessError> {
    let mut unique = Vec::new();
    for owner in owners {
        if !unique.iter().any(|other| Arc::ptr_eq(other, &owner)) {
            unique.push(owner);
        }
    }
    let mut deferred = Vec::new();
    let mut close_error = None;
    for owner in unique {
        match owner.try_lock() {
            Ok(mut agent) => {
                agent.unregister_live_owner(owner_epoch);
                if let Err(error) = agent.try_close() {
                    close_error.get_or_insert(HeadlessError::Agent(error));
                }
            }
            Err(std::sync::TryLockError::WouldBlock) => deferred.push(Arc::clone(&owner)),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                close_error.get_or_insert_with(|| {
                    HeadlessError::Io(io::Error::other("owner cleanup lock poisoned"))
                });
            }
        }
    }
    let mut cleanup_done = None;
    if !deferred.is_empty() {
        // At most one cleanup thread per host, using only captured owners.
        // The caller waits for it with a bound; an embedding that remains
        // alive past that bound still runs the final close hooks.
        let (done_tx, done_rx) = mpsc::channel();
        cleanup_done = Some(done_rx);
        thread::Builder::new()
            .name("zenpi-owner-cleanup".into())
            .spawn(move || {
                for owner in deferred {
                    match owner.lock() {
                        Ok(mut agent) => {
                            agent.unregister_live_owner(owner_epoch);
                            if let Err(error) = agent.try_close() {
                                eprintln!("zenpi: deferred owner cleanup failed: {error}");
                            }
                        }
                        Err(error) => {
                            eprintln!("zenpi: deferred owner cleanup lock failed: {error}")
                        }
                    }
                }
                let _ = done_tx.send(());
            })?;
    }
    close_error.map_or(Ok(cleanup_done), Err)
}

#[allow(clippy::too_many_arguments)]
fn handle_runtime_event<W: Write>(
    event: crate::runtime::RuntimeEvent<AsyncProcessResult, AgentError>,
    jobs: &mut HashMap<crate::runtime::JobId, AsyncWork>,
    request_to_job: &mut HashMap<String, crate::runtime::JobId>,
    output: &mut W,
    event_sequence: &mut u64,
    replay: &mut ReplayState,
    pool: &mut ProjectOwnerPool,
    pending_steers: &mut VecDeque<PendingSteer>,
    pending_inputs: &mut Vec<PendingInputResponse>,
    pending_shutdown: &mut Option<(Option<String>, String, u16)>,
    stopping: bool,
    shutdown_sent: bool,
) -> Result<bool, HeadlessError> {
    use crate::runtime::{JobOutcome, RuntimeEvent};
    match event {
        RuntimeEvent::Accepted { id, queued } => {
            let Some(work) = jobs.get(&id) else {
                return Ok(false);
            };
            write_runtime_lifecycle_event(
                output,
                event_sequence,
                replay,
                work,
                json!({
                    "type": "request_accepted",
                    "runtime_job_id": id.get(),
                    "queued": queued,
                }),
            )?;
            Ok(false)
        }
        RuntimeEvent::Started { id } => {
            let Some(work) = jobs.get(&id) else {
                return Ok(false);
            };
            write_runtime_lifecycle_event(
                output,
                event_sequence,
                replay,
                work,
                json!({
                    "type": "request_started",
                    "runtime_job_id": id.get(),
                }),
            )?;
            Ok(false)
        }
        RuntimeEvent::Queued { id, depth } => {
            let Some(work) = jobs.get(&id) else {
                return Ok(false);
            };
            write_runtime_lifecycle_event(
                output,
                event_sequence,
                replay,
                work,
                json!({
                    "type": "request_queued",
                    "runtime_job_id": id.get(),
                    "depth": depth,
                }),
            )?;
            Ok(false)
        }
        RuntimeEvent::CancelRequested { id } => {
            let Some(work) = jobs.get(&id) else {
                return Ok(false);
            };
            write_runtime_lifecycle_event(
                output,
                event_sequence,
                replay,
                work,
                json!({
                    "type": "cancel_requested",
                    "runtime_job_id": id.get(),
                }),
            )?;
            Ok(false)
        }
        RuntimeEvent::Completed { id, outcome } => {
            let Some(meta) = jobs.get(&id) else {
                return Ok(false);
            };
            // Preserve the turn ID for a steer that was received before the
            // worker could publish it.  The completed job is removed below,
            // so this is the last reliable place to capture the correlation.
            let completed_turn_id = meta
                .turn_id
                .lock()
                .map_err(|_| event_mailbox_headless_error())?
                .clone();
            for pending in pending_steers.iter_mut() {
                if pending.target_job == id && pending.superseded_turn_id.is_none() {
                    pending.superseded_turn_id = completed_turn_id.clone();
                }
            }
            let Some(meta) = jobs.remove(&id) else {
                // The host may have discarded a job after observing a
                // terminal event; never turn that benign race into a panic.
                return Ok(false);
            };
            replay.emission_project = Some(meta.project.clone());
            if let JobOutcome::Succeeded(AsyncProcessResult::NewSession(committed)) = &outcome {
                pool.accept_new_session(committed);
                replay.emission_project = Some(committed.context.clone());
                if let Some(id) = &meta.id {
                    replay
                        .request_projects
                        .insert(id.clone(), committed.context.clone());
                }
                let owner = pool
                    .owner(&committed.context.project_id)
                    .ok_or_else(|| io::Error::other("committed new session owner missing"))?;
                let agent = owner.lock().map_err(|_| event_mailbox_headless_error())?;
                replay.reset_for_session(agent.session(), meta.id.as_deref(), *event_sequence)
                    .map_err(|error| io::Error::other(format!("new session created and committed at {}; reconnect to recover receipt: {error}", committed.path.display())))?;
                *event_sequence = (*event_sequence).max(replay.next_sequence);
            }
            if let Some(request_id) = meta.id.as_ref() {
                request_to_job.remove(request_id);
            }
            // Drain the whole mailbox before writing the terminal response.
            // A client must be able to treat that response as a strict
            // completion boundary: once it is observed, no progress event
            // for the same request may still be waiting behind it. The
            // per-request mailbox (rather than the global Agent queue) keeps
            // queued jobs from being mis-correlated.
            drain_job_mailbox(&meta, output, event_sequence, replay)?;
            output.flush()?;
            match outcome {
                JobOutcome::Succeeded(result) => {
                    let data = match result {
                        AsyncProcessResult::NewSession(committed) => committed.data,
                        AsyncProcessResult::Turn(result) => json!({
                            "submission": result.submission,
                            "assistant": result.assistant,
                        }),
                        AsyncProcessResult::UserShell(result)
                        | AsyncProcessResult::ResourceControl(result) => result,
                    };
                    write_cached_response(
                        output,
                        StdioResponse::success(meta.id.clone(), meta.command, Some(data))
                            .for_version(meta.version),
                        replay,
                    )?;
                }
                JobOutcome::Failed(error) => write_cached_response(
                    output,
                    StdioResponse::error_with_code(
                        meta.id.clone(),
                        meta.command,
                        error.code(),
                        error.to_string(),
                    )
                    .for_version(meta.version),
                    replay,
                )?,
                JobOutcome::Cancelled => write_cached_response(
                    output,
                    StdioResponse::error_with_code(
                        meta.id.clone(),
                        meta.command,
                        "backend_cancelled",
                        "request was cancelled",
                    )
                    .for_version(meta.version),
                    replay,
                )?,
                JobOutcome::Panicked => write_cached_response(
                    output,
                    StdioResponse::error_with_code(
                        meta.id.clone(),
                        meta.command,
                        "runtime_panic",
                        "background request panicked",
                    )
                    .for_version(meta.version),
                    replay,
                )?,
            }
            Ok(false)
        }
        RuntimeEvent::Rejected { id, reason } => {
            let Some(meta) = jobs.remove(&id) else {
                return Ok(false);
            };
            if let Some(request_id) = meta.id.as_ref() {
                request_to_job.remove(request_id);
            }
            let (code, message) = match reason {
                crate::runtime::SubmitError::QueueFull => (
                    "runtime_queue_full",
                    "runtime rejected the request because its pending queue is full",
                ),
                crate::runtime::SubmitError::Closed => (
                    "runtime_closed",
                    "runtime rejected the request while shutting down",
                ),
                crate::runtime::SubmitError::SpawnFailed => (
                    "runtime_spawn_failed",
                    "runtime could not start a job thread; retry",
                ),
            };
            replay.emission_project = Some(meta.project.clone());
            let response =
                StdioResponse::error_with_code(meta.id.clone(), meta.command, code, message)
                    .for_version(meta.version);
            if reason == crate::runtime::SubmitError::QueueFull {
                write_retryable_response(output, response, replay)?;
            } else {
                write_cached_response(output, response, replay)?;
            }
            Ok(false)
        }
        RuntimeEvent::Closed => {
            close_input_responses(pending_inputs, output, replay)?;
            if let Some((id, command, version)) = pending_shutdown.take() {
                write_cached_versioned_response(
                    output,
                    StdioResponse::success(
                        id,
                        command,
                        Some(json!({"closing": true, "drained": true})),
                    ),
                    version,
                    replay,
                )?;
            }
            Ok(stopping && shutdown_sent && jobs.is_empty())
        }
    }
}

pub(super) fn queue_slash_command(
    command: Command,
    session_id: &str,
    id: Option<&str>,
) -> Result<Command, crate::protocol::ProtocolError> {
    if let Command::Slash { input } = &command
        && let Some(request) = crate::slash_actions::output_control_request(
            session_id,
            id.unwrap_or("output-control"),
            input,
        )
        .map_err(|e| crate::protocol::ProtocolError::InvalidJson(e.to_string()))?
    {
        return Ok(Command::ToolOutput(request));
    }
    if let Command::Slash { input } = &command
        && let Some(request) = crate::slash_actions::tree_control_request(
            session_id,
            id.unwrap_or("tree-control"),
            input,
        )
        .map_err(|e| crate::protocol::ProtocolError::InvalidJson(e.to_string()))?
    {
        return Ok(Command::Tree(request));
    }
    if let Command::Slash { input } = &command
        && let Some(request) =
            crate::slash_actions::input_queue_control_request(session_id, id.unwrap_or(""), input)
                .map_err(|e| crate::protocol::ProtocolError::InvalidJson(e.to_string()))?
    {
        return Ok(Command::InputQueue(request));
    }
    Ok(command)
}

pub(super) struct PendingInputResponse {
    pub(super) project: ProjectContext,
    pub(super) id: Option<String>,
    pub(super) version: u16,
    pub(super) ticket: crate::input_queue::InputTicket,
}
pub(super) fn input_response(
    id: Option<String>,
    result: Result<crate::input_queue::InputQueueReply, String>,
) -> StdioResponse {
    match result {
        Ok(reply) => StdioResponse::success(id, "input_queue", Some(json!(reply))),
        Err(error) => StdioResponse::error_with_code(id, "input_queue", "input_queue_error", error),
    }
}
fn drain_input_responses<W: Write>(
    pending: &mut Vec<PendingInputResponse>,
    output: &mut W,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    let mut index = 0;
    while index < pending.len() {
        let result = match pending[index].ticket.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                index += 1;
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("input owner closed before receipt".into())
            }
        };
        let item = pending.remove(index);
        replay.emission_project = Some(item.project.clone());
        write_cached_versioned_response(
            output,
            input_response(item.id, result),
            item.version,
            replay,
        )?;
    }
    Ok(())
}

fn close_input_responses<W: Write>(
    pending: &mut Vec<PendingInputResponse>,
    output: &mut W,
    replay: &mut ReplayState,
) -> Result<(), HeadlessError> {
    for item in pending.drain(..) {
        // This cancels only tickets not yet serviced. A detached owner may
        // already be applying one, so an unavailable receipt is not proof
        // that its durable queue mutation was cancelled.
        item.ticket.cancel();
        let response = match item.ticket.try_recv() {
            Ok(result) => input_response(item.id, result),
            Err(_) => StdioResponse::error_with_code(
                item.id,
                "input_queue",
                "input_queue_result_unknown",
                "runtime closed before the input receipt; the input may have been applied; inspect the input queue before retrying",
            ),
        };
        replay.emission_project = Some(item.project);
        write_cached_versioned_response(output, response, item.version, replay)?;
    }
    Ok(())
}

/// Turn deferred steer intents into a cancel/reissue pair once the original
/// job has a durable turn ID.  Cancellation and the replacement submission
/// use the same FIFO runtime channel, so the worker cannot start the reissue
/// before it has observed the cancellation request.  If either channel is
/// temporarily full the intent stays in this queue instead of being dropped
/// or surfacing a misleading `no_active_turn` error.
#[allow(clippy::too_many_arguments)]
fn promote_pending_steers<W, F>(
    runner: &crate::runtime::BackgroundRunner<AsyncRequest, AsyncProcessResult, AgentError, F>,
    jobs: &mut HashMap<crate::runtime::JobId, AsyncWork>,
    request_to_job: &mut HashMap<String, crate::runtime::JobId>,
    pending_steers: &mut VecDeque<PendingSteer>,
    output: &mut W,
    replay: &mut ReplayState,
    stopping: bool,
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
    // Process only the requests present at entry.  A failed `try_submit` is
    // requeued for the next scheduler tick and must not spin indefinitely in
    // one call when the command channel remains full.
    let attempts = pending_steers.len();
    for _ in 0..attempts {
        let Some(mut pending) = pending_steers.pop_front() else {
            break;
        };
        replay.emission_project = Some(pending.project.clone());
        if stopping {
            write_cached_versioned_response(
                output,
                StdioResponse::error_with_code(
                    pending.id,
                    pending.command,
                    "runtime_closed",
                    "steer was discarded while shutting down",
                ),
                pending.version,
                replay,
            )?;
            continue;
        }

        let active_turn_id = jobs
            .get(&pending.target_job)
            .map(|work| {
                work.turn_id
                    .lock()
                    .map(|turn_id| turn_id.clone())
                    .map_err(|_| event_mailbox_headless_error())
            })
            .transpose()?
            .flatten();
        if let Some(turn_id) = active_turn_id {
            if pending
                .expected_turn_id
                .as_deref()
                .is_some_and(|expected| expected != turn_id)
            {
                write_cached_versioned_response(
                    output,
                    StdioResponse::error_with_code(
                        pending.id,
                        pending.command,
                        "expected_turn_mismatch",
                        "expected turn does not match the active request",
                    ),
                    pending.version,
                    replay,
                )?;
                continue;
            }
            pending.superseded_turn_id = Some(turn_id);
        }

        if jobs.contains_key(&pending.target_job) {
            // Do not cancel before the original admission publishes its
            // turn ID.  Cancelling in this narrow window can make the worker
            // return before `Agent::submit`, which would leave no durable
            // parent for a reissue.  The next scheduler tick retries after
            // the ID becomes visible.
            if pending.superseded_turn_id.is_none() {
                enqueue_pending_steer(pending_steers, pending, output, replay)?;
                continue;
            }
            if !pending.cancel_sent {
                match runner.try_cancel(pending.target_job) {
                    Ok(()) => pending.cancel_sent = true,
                    Err(crate::runtime::SubmitError::QueueFull) => {
                        enqueue_pending_steer(pending_steers, pending, output, replay)?;
                        continue;
                    }
                    Err(
                        crate::runtime::SubmitError::Closed
                        | crate::runtime::SubmitError::SpawnFailed,
                    ) => {
                        write_cached_versioned_response(
                            output,
                            StdioResponse::error_with_code(
                                pending.id,
                                pending.command,
                                "runtime_closed",
                                "runtime closed before steer cancellation was admitted",
                            ),
                            pending.version,
                            replay,
                        )?;
                        continue;
                    }
                }
            }
        }

        if let Some(superseded_turn_id) = pending.superseded_turn_id.clone() {
            let (request, events, started_turn_id) =
                AsyncRequest::reissue(pending.text.clone(), superseded_turn_id);
            match runner.try_submit(request.with_owner(&pending.owner, &pending.project)) {
                Ok(job_id) => {
                    jobs.insert(
                        job_id,
                        AsyncWork {
                            project: pending.project.clone(),
                            id: pending.id.clone(),
                            command: pending.command,
                            version: pending.version,
                            events,
                            turn_id: started_turn_id,
                        },
                    );
                    if let Some(request_id) = pending.id {
                        request_to_job.insert(request_id, job_id);
                    }
                }
                Err(crate::runtime::SubmitError::QueueFull) => {
                    // Keep the captured ID: the cancellation may already have
                    // been consumed by the worker while the command queue was
                    // full for the replacement request.
                    enqueue_pending_steer(pending_steers, pending, output, replay)?;
                }
                Err(
                    crate::runtime::SubmitError::Closed | crate::runtime::SubmitError::SpawnFailed,
                ) => {
                    write_cached_versioned_response(
                        output,
                        StdioResponse::error_with_code(
                            pending.id,
                            pending.command,
                            "runtime_closed",
                            "runtime closed before steer reissue was admitted",
                        ),
                        pending.version,
                        replay,
                    )?;
                }
            }
        } else {
            // If the original completed before its turn ID became visible,
            // retain explicit steer semantics. A steer must never silently
            // become a new prompt after the active turn has gone idle; the
            // agent will return a typed `no_active_turn` submission instead.
            let request = TurnInputRequest {
                message: pending.text.clone(),
                expected_turn_id: pending.expected_turn_id.clone(),
                mode: crate::protocol::TurnMode::Steer,
                attachments: Vec::new(),
            };
            let (request, events, started_turn_id) = AsyncRequest::new(request);
            match runner.try_submit(request.with_owner(&pending.owner, &pending.project)) {
                Ok(job_id) => {
                    jobs.insert(
                        job_id,
                        AsyncWork {
                            project: pending.project.clone(),
                            id: pending.id.clone(),
                            command: pending.command,
                            version: pending.version,
                            events,
                            turn_id: started_turn_id,
                        },
                    );
                    if let Some(request_id) = pending.id {
                        request_to_job.insert(request_id, job_id);
                    }
                }
                Err(crate::runtime::SubmitError::QueueFull) => {
                    enqueue_pending_steer(pending_steers, pending, output, replay)?;
                }
                Err(
                    crate::runtime::SubmitError::Closed | crate::runtime::SubmitError::SpawnFailed,
                ) => {
                    write_cached_versioned_response(
                        output,
                        StdioResponse::error_with_code(
                            pending.id,
                            pending.command,
                            "runtime_closed",
                            "runtime closed before steer was admitted",
                        ),
                        pending.version,
                        replay,
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Ask the platform allocator to return freed empty magazines/pages to the OS
/// when a headless worker transitions from active turn execution back to idle.
/// Keeps post-task fleet RSS compact without affecting active throughput.
fn release_idle_allocator_pages() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: Passing NULL for `zone` and `0` for `goal` is Apple's
        // documented `<malloc/malloc.h>` API to release as many unused pages as
        // possible across all registered malloc zones.
        unsafe {
            let _ = malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: `malloc_trim(0)` is glibc's documented API to release free
        // heap pages back to the kernel.
        unsafe {
            let _ = malloc_trim(0);
        }
    }
}
