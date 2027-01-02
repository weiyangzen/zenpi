//! Turn admission, steering/reissue, active turn execution loop, and provider completion cycle.

use std::{
    collections::BTreeMap,
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::Value;

use super::attachments::attachment_journal_metadata;
use super::session_ops::{extension_agent_error, tool_failure, tool_operation_id};
use super::tools_exec::{over_budget_calls, validate_provider_calls};
use super::{
    Agent, AgentError, AgentEvent, AgentPhase, MAX_BUFFERED_AGENT_EVENTS, NEXT_ID,
    NotSubmittedReason, ProcessResult, ToolInvocationOutcome, ToolRuntime, Turn, TurnInputRequest,
    TurnRole, TurnSubmission, WorkerExecutionBinding, bound_event_buffer, emit_tool_event,
};
use crate::{
    approval::ApprovalCoordinator,
    backend::{BackendError, CompletionRequest, ProviderEvent},
    protocol::{MAX_ID_BYTES, MAX_TEXT_BYTES, TurnMode},
    protocols::content,
    session::SessionStore,
};

impl Agent {
    /// Admit a request without invoking the backend.  This named boundary is
    /// useful to UIs that want to render acceptance immediately.
    pub fn submit(&mut self, request: TurnInputRequest) -> Result<TurnSubmission, AgentError> {
        self.submit_with_cancel(request, || false)
    }

    pub fn submit_with_cancel(
        &mut self,
        request: TurnInputRequest,
        cancelled: impl Fn() -> bool,
    ) -> Result<TurnSubmission, AgentError> {
        if crate::slash::resource_input_candidate(&request.message) && cancelled() {
            return Err(BackendError::Cancelled.into());
        }
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase == AgentPhase::Idle
            && let Some(reason) = self.automation_vetoed()
        {
            self.events.push(AgentEvent::Warning {
                message: format!(
                    "{reason}; automation is suspended, /recovery inspect for details"
                ),
            });
        }
        if request.message.trim().is_empty() {
            let submission = TurnSubmission::NotSubmitted {
                reason: NotSubmittedReason::EmptyInput,
            };
            self.events.push(AgentEvent::TurnRejected {
                reason: NotSubmittedReason::EmptyInput,
            });
            return Ok(submission);
        }
        if request.message.len() > MAX_TEXT_BYTES {
            return Err(AgentError::InvalidTurn(format!(
                "prompt exceeds {MAX_TEXT_BYTES} bytes"
            )));
        }
        if request.message.trim_start().starts_with('!') {
            return Err(AgentError::InvalidTurn(
                "explicit ! input must use the local user-shell owner, not a provider turn".into(),
            ));
        }
        let mut attachments = self.pending_attachments.clone();
        attachments.extend(request.attachments);
        if attachments.len() > crate::backend::MAX_ATTACHMENTS_PER_TURN {
            return Err(AgentError::InvalidTurn(format!(
                "prompt exceeds {} attachments",
                crate::backend::MAX_ATTACHMENTS_PER_TURN
            )));
        }
        for attachment in &attachments {
            attachment.validate()?;
        }
        let current = self.active_turn_id.as_deref();
        if request
            .expected_turn_id
            .as_deref()
            .is_some_and(|expected| Some(expected) != current)
        {
            let submission = TurnSubmission::NotSubmitted {
                reason: NotSubmittedReason::ExpectedTurnMismatch,
            };
            self.events.push(AgentEvent::TurnRejected {
                reason: NotSubmittedReason::ExpectedTurnMismatch,
            });
            return Ok(submission);
        }

        let result = match request.mode {
            TurnMode::StartOrSteer if current.is_none() => self.start_new(
                request.message,
                attachments,
                TurnMode::StartOrSteer,
                &cancelled,
            ),
            TurnMode::StartOrSteer => self.steer_existing(request.message, attachments, &cancelled),
            TurnMode::StartIfIdle if current.is_some() => {
                let submission = TurnSubmission::NotSubmitted {
                    reason: NotSubmittedReason::NotIdle,
                };
                self.events.push(AgentEvent::TurnRejected {
                    reason: NotSubmittedReason::NotIdle,
                });
                Ok(submission)
            }
            TurnMode::StartIfIdle => self.start_new(
                request.message,
                attachments,
                TurnMode::StartIfIdle,
                &cancelled,
            ),
            TurnMode::Steer if current.is_none() => {
                let submission = TurnSubmission::NotSubmitted {
                    reason: NotSubmittedReason::NoActiveTurn,
                };
                self.events.push(AgentEvent::TurnRejected {
                    reason: NotSubmittedReason::NoActiveTurn,
                });
                Ok(submission)
            }
            TurnMode::Steer if !self.active_steerable => {
                let submission = TurnSubmission::NotSubmitted {
                    reason: NotSubmittedReason::ActiveTurnNotSteerable,
                };
                self.events.push(AgentEvent::TurnRejected {
                    reason: NotSubmittedReason::ActiveTurnNotSteerable,
                });
                Ok(submission)
            }
            TurnMode::Steer => self.steer_existing(request.message, attachments, &cancelled),
        };
        if result.as_ref().is_ok_and(TurnSubmission::accepted) {
            self.pending_attachments.clear();
        }
        result
    }

    pub fn start_or_steer_turn(
        &mut self,
        mut request: TurnInputRequest,
    ) -> Result<TurnSubmission, AgentError> {
        request.mode = TurnMode::StartOrSteer;
        self.submit(request)
    }

    pub fn start_turn_if_idle(
        &mut self,
        mut request: TurnInputRequest,
    ) -> Result<TurnSubmission, AgentError> {
        request.mode = TurnMode::StartIfIdle;
        self.submit(request)
    }

    pub fn steer_turn(
        &mut self,
        mut request: TurnInputRequest,
    ) -> Result<TurnSubmission, AgentError> {
        request.mode = TurnMode::Steer;
        self.submit(request)
    }

    fn start_new(
        &mut self,
        message: String,
        attachments: Vec<crate::backend::InputAttachment>,
        mode: TurnMode,
        cancelled: &impl Fn() -> bool,
    ) -> Result<TurnSubmission, AgentError> {
        self.repair_input_projections()?;
        let snapshot = self.resource_snapshot();
        let (provenance, rendered) = self.prepare_resource_input(&snapshot, &message, cancelled)?;
        let turn_id = next_id("turn");
        let mut turn = Turn::new(turn_id.clone(), TurnRole::User, message);
        let materialized = self.materialize_attachments(&turn_id, &attachments)?;
        if !attachments.is_empty() {
            turn.metadata = Some(serde_json::json!({
                "attachments": attachment_journal_metadata(&materialized),
            }));
        }
        // Ordered content is the protocol authority for what this turn holds;
        // the attachment list above stays for readers that predate the field.
        if let Some(content) = self.turn_content_metadata(&turn, &materialized)? {
            turn.metadata.get_or_insert_with(|| serde_json::json!({}))
                [content::STORED_CONTENT_FIELD] = content;
        }
        if let Some(provenance) = provenance {
            turn.metadata.get_or_insert_with(|| serde_json::json!({}))["resource"] = provenance;
        }
        if rendered.is_some() && cancelled() {
            return Err(BackendError::Cancelled.into());
        }
        turn.validate()?;
        self.session.append_turn(turn)?;
        self.active_resource_inputs.clear();
        if let Some(rendered) = rendered {
            self.active_resource_inputs
                .insert(turn_id.clone(), rendered);
        }
        self.active_resources = Some(snapshot);
        self.active_attachments = materialized;
        self.active_turn_id = Some(turn_id.clone());
        self.input_port.set_scope(Some(&turn_id));
        self.phase = AgentPhase::Running;
        self.active_steerable = true;
        self.last_error = None;
        let submission = TurnSubmission::Started {
            turn_id: turn_id.clone(),
        };
        self.events.push(AgentEvent::TurnAccepted { turn_id, mode });
        Ok(submission)
    }

    fn steer_existing(
        &mut self,
        message: String,
        attachments: Vec<crate::backend::InputAttachment>,
        cancelled: &impl Fn() -> bool,
    ) -> Result<TurnSubmission, AgentError> {
        if self
            .active_attachments
            .len()
            .saturating_add(attachments.len())
            > crate::backend::MAX_ATTACHMENTS_PER_TURN
        {
            return Err(AgentError::InvalidTurn(format!(
                "active turn exceeds {} attachments",
                crate::backend::MAX_ATTACHMENTS_PER_TURN
            )));
        }
        let turn_id = self
            .active_turn_id
            .clone()
            .ok_or(AgentError::NoActiveTurn)?;
        let snapshot = self
            .active_resources
            .clone()
            .unwrap_or_else(|| self.resource_snapshot());
        let (provenance, rendered) = self.prepare_resource_input(&snapshot, &message, cancelled)?;
        if rendered.as_ref().is_some_and(|text| {
            self.active_resource_inputs
                .values()
                .map(String::len)
                .sum::<usize>()
                .saturating_add(text.len())
                > MAX_TEXT_BYTES
        }) {
            return Err(AgentError::InvalidTurn(
                "active resource inputs exceed turn limit".into(),
            ));
        }
        let input_id = next_id("input");
        let mut turn =
            Turn::with_parent(input_id.clone(), turn_id.clone(), TurnRole::User, message);
        let materialized = self.materialize_attachments(&input_id, &attachments)?;
        if !attachments.is_empty() {
            turn.metadata = Some(serde_json::json!({
                "attachments": attachment_journal_metadata(&materialized),
            }));
        }
        if let Some(content) = self.turn_content_metadata(&turn, &materialized)? {
            turn.metadata.get_or_insert_with(|| serde_json::json!({}))
                [content::STORED_CONTENT_FIELD] = content;
        }
        if let Some(provenance) = provenance {
            turn.metadata.get_or_insert_with(|| serde_json::json!({}))["resource"] = provenance;
        }
        if rendered.is_some() && cancelled() {
            return Err(BackendError::Cancelled.into());
        }
        turn.validate()?;
        self.session.append_turn(turn)?;
        if let Some(rendered) = rendered {
            self.active_resource_inputs.insert(input_id, rendered);
        }
        self.active_attachments.extend(materialized);
        self.phase = AgentPhase::Running;
        self.last_error = None;
        let submission = TurnSubmission::Steered {
            turn_id: turn_id.clone(),
        };
        self.events.push(AgentEvent::TurnAccepted {
            turn_id,
            mode: TurnMode::Steer,
        });
        Ok(submission)
    }

    fn start_reissued(
        &mut self,
        message: String,
        superseded_turn_id: &str,
        cancelled: &impl Fn() -> bool,
    ) -> Result<TurnSubmission, AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        if message.trim().is_empty() || message.len() > MAX_TEXT_BYTES {
            return Err(AgentError::InvalidTurn(
                "steer reissue message is empty or too large".into(),
            ));
        }
        if superseded_turn_id.trim().is_empty() || superseded_turn_id.len() > MAX_ID_BYTES {
            return Err(AgentError::InvalidTurn(
                "superseded turn ID is invalid".into(),
            ));
        }
        self.repair_input_projections()?;
        let turn_id = next_id("turn");
        let snapshot = self.resource_snapshot();
        let (provenance, rendered) = self.prepare_resource_input(&snapshot, &message, cancelled)?;
        let staged = std::mem::take(&mut self.pending_attachments);
        if staged.len() > crate::backend::MAX_ATTACHMENTS_PER_TURN {
            self.pending_attachments = staged;
            return Err(AgentError::InvalidTurn(format!(
                "prompt exceeds {} attachments",
                crate::backend::MAX_ATTACHMENTS_PER_TURN
            )));
        }
        let materialized = match self.materialize_attachments(&turn_id, &staged) {
            Ok(materialized) => materialized,
            Err(error) => {
                self.pending_attachments = staged;
                return Err(error);
            }
        };
        let mut turn = Turn::with_parent(
            turn_id.clone(),
            superseded_turn_id.to_owned(),
            TurnRole::User,
            message,
        );
        let mut metadata = serde_json::Map::new();
        metadata.insert(
            "steer".into(),
            serde_json::json!({
                "strategy": "cancel_reissue",
                "superseded_turn_id": superseded_turn_id,
            }),
        );
        if !materialized.is_empty() {
            metadata.insert(
                "attachments".into(),
                serde_json::json!(attachment_journal_metadata(&materialized)),
            );
        }
        let stored = match self.turn_content_metadata(&turn, &materialized) {
            Ok(stored) => stored,
            Err(error) => {
                self.pending_attachments = staged;
                return Err(error.into());
            }
        };
        if let Some(content) = stored {
            metadata.insert(content::STORED_CONTENT_FIELD.into(), content);
        }
        if let Some(provenance) = provenance {
            metadata.insert("resource".into(), provenance);
        }
        turn.metadata = Some(Value::Object(metadata));
        if rendered.is_some() && cancelled() {
            self.pending_attachments = staged;
            return Err(BackendError::Cancelled.into());
        }
        if let Err(error) = turn.validate() {
            self.pending_attachments = staged;
            return Err(error);
        }
        if let Err(error) = self.session.append_turn(turn) {
            self.pending_attachments = staged;
            return Err(error.into());
        }
        self.active_resources = Some(snapshot);
        self.active_resource_inputs.clear();
        if let Some(rendered) = rendered {
            self.active_resource_inputs
                .insert(turn_id.clone(), rendered);
        }
        self.active_attachments = materialized;
        self.active_turn_id = Some(turn_id.clone());
        self.input_port.set_scope(Some(&turn_id));
        self.phase = AgentPhase::Running;
        self.active_steerable = true;
        self.last_error = None;
        self.events.push(AgentEvent::TurnAccepted {
            turn_id: turn_id.clone(),
            mode: TurnMode::Steer,
        });
        Ok(TurnSubmission::Steered { turn_id })
    }

    /// Run the currently admitted turn and append the normalized assistant
    /// response.  The active marker is cleared on both success and failure so
    /// a failed provider cannot strand the process in a permanently busy state.
    pub fn run_active_turn(&mut self) -> Result<Option<Turn>, AgentError> {
        self.run_active_turn_cancelable(|| false)
    }

    /// Run the active turn while allowing the host to veto a completion
    /// before it is persisted. This keeps a late cancellation from leaking an
    /// assistant answer into the journal after the caller requested stop.
    pub fn run_active_turn_cancelable<F>(
        &mut self,
        is_cancelled: F,
    ) -> Result<Option<Turn>, AgentError>
    where
        F: Fn() -> bool,
    {
        let mut events = Vec::new();
        let turn_id = self.active_turn_id.clone();
        let result = self.run_active_turn_cancelable_with_events(is_cancelled, &mut |event| {
            events.push(event);
            Ok(())
        });
        for event in events {
            self.events.push(AgentEvent::Provider {
                // Capture the ID before the run clears the active marker on
                // success/failure; provider events must remain correlated to
                // the turn that produced them.
                turn_id: turn_id.clone().unwrap_or_else(|| "unknown".into()),
                event,
            });
        }
        bound_event_buffer(&mut self.events, MAX_BUFFERED_AGENT_EVENTS);
        result
    }

    pub fn run_active_turn_cancelable_with_events<F, E>(
        &mut self,
        is_cancelled: F,
        provider_sink: &mut E,
    ) -> Result<Option<Turn>, AgentError>
    where
        F: Fn() -> bool,
        E: FnMut(ProviderEvent) -> Result<(), BackendError>,
    {
        let host_approval = self.approval_coordinator();
        let host_epoch = host_approval
            .as_ref()
            .map(ApprovalCoordinator::cancellation_epoch);
        let is_cancelled = || {
            is_cancelled()
                || host_approval
                    .as_ref()
                    .is_some_and(|host| Some(host.cancellation_epoch()) != host_epoch)
        };
        let turn_id = self
            .active_turn_id
            .clone()
            .ok_or(AgentError::NoActiveTurn)?;
        let provider_operation = crate::session::InterruptedOperation {
            operation_id: format!("provider-{turn_id}"),
            kind: crate::session::OperationKind::Provider,
            turn_id: turn_id.clone(),
            retry_requires_confirmation: false,
        };
        // This scope ends before any provider or tool dispatch. A failed
        // reservation or begin marker must expire the admitted input scope,
        // while keeping its durable user turn and received queue entries.
        let mut concurrency_reserved = false;
        let admission = (|| -> Result<(), AgentError> {
            if let Some(governance) = self.governance.as_ref() {
                governance
                    .ensure_within_limits()
                    .map_err(|error| AgentError::Governance(error.to_string()))?;
            }
            if let Some(governance) = self.governance.as_mut() {
                governance
                    .charge(crate::governance::ResourceKind::Concurrency, 1)
                    .map_err(|error| AgentError::Governance(error.to_string()))?;
                concurrency_reserved = true;
                governance
                    .persist(&mut self.session)
                    .map_err(|error| AgentError::Governance(error.to_string()))?;
            }
            self.session.begin_operation_with_key(
                &provider_operation,
                &provider_idempotency_key(&turn_id),
            )?;
            Ok(())
        })();
        if let Err(error) = admission {
            self.last_error = Some(error.to_string());
            self.phase = AgentPhase::Idle;
            self.active_turn_id = None;
            self.input_port.set_scope(None);
            self.release_turn_staging_buffers();
            self.events.push(AgentEvent::Error {
                message: error.to_string(),
            });
            if concurrency_reserved {
                self.release_turn_concurrency();
            }
            // Do not finish or clear recovery records here: a failed journal
            // write may have persisted a marker. No old attempt is replayed.
            return Err(error);
        }
        let max_tool_iterations = self.max_tool_iterations;
        self.notify_extensions(
            crate::extension_runtime::HookKind::AgentStart,
            Some(&turn_id),
            "turn",
            &is_cancelled,
        );
        let completion =
            self.complete_with_tools(&turn_id, max_tool_iterations, &is_cancelled, provider_sink);
        self.notify_extensions(
            crate::extension_runtime::HookKind::AgentEnd,
            Some(&turn_id),
            if completion.is_ok() {
                "complete"
            } else {
                "failed"
            },
            &|| false,
        );
        let completion = match completion {
            Ok(completion) => completion,
            Err(error) => {
                let outcome = if matches!(
                    error,
                    AgentError::Backend(BackendError::Cancelled | BackendError::Steered)
                ) {
                    crate::session::OperationOutcome::Cancelled
                } else if matches!(
                    error,
                    AgentError::Backend(
                        BackendError::Transport(_)
                            | BackendError::HttpStatus { .. }
                            | BackendError::InvalidResponse(_)
                    )
                ) {
                    // The request may have reached the provider. A transport
                    // or partial-response failure is therefore unknown, not
                    // evidence that retrying is harmless.
                    crate::session::OperationOutcome::UnknownOutcome
                } else {
                    crate::session::OperationOutcome::Failed
                };
                self.last_error = Some(error.to_string());
                self.phase = AgentPhase::Idle;
                self.active_turn_id = None;
                self.input_port.set_scope(None);
                self.release_turn_staging_buffers();
                self.events.push(AgentEvent::Error {
                    message: error.to_string(),
                });
                self.session
                    .finish_operation(&provider_operation.operation_id, outcome)?;
                self.release_turn_concurrency();
                return Err(error);
            }
        };
        if is_cancelled() {
            let error = BackendError::Cancelled;
            self.last_error = Some(error.to_string());
            self.phase = AgentPhase::Idle;
            self.active_turn_id = None;
            self.input_port.set_scope(None);
            self.release_turn_staging_buffers();
            self.session.finish_operation(
                &provider_operation.operation_id,
                crate::session::OperationOutcome::Cancelled,
            )?;
            self.release_turn_concurrency();
            return Err(error.into());
        }
        let mut assistant = Turn::with_parent(
            next_id("assistant"),
            turn_id.clone(),
            TurnRole::Assistant,
            completion.content,
        );
        let mut metadata = serde_json::Map::new();
        if let Some(usage) = completion.usage {
            metadata.insert("usage".into(), serde_json::json!(usage));
        }
        if let Some(request) = self.pending_request_metadata.take() {
            metadata.insert(crate::trajectory::REQUEST_METADATA_KEY.into(), request);
        }
        if let Some(response_id) = completion.response_id {
            metadata.insert("response_id".into(), serde_json::json!(response_id));
        }
        if let Some(model) = completion.model {
            metadata.insert("model".into(), serde_json::json!(model));
        }
        if let Some(refusal) = completion.refusal {
            metadata.insert("refusal".into(), serde_json::json!(refusal));
        }
        if !completion.annotations.is_empty() {
            metadata.insert("annotations".into(), Value::Array(completion.annotations));
        }
        if completion.stop_reason == crate::backend::StopReason::Length {
            metadata.insert(
                "stop_reason".into(),
                serde_json::json!(completion.stop_reason),
            );
        }
        assistant.metadata = (!metadata.is_empty()).then_some(Value::Object(metadata));
        if let Err(error) = assistant.validate() {
            self.last_error = Some(error.to_string());
            self.phase = AgentPhase::Idle;
            self.active_turn_id = None;
            self.input_port.set_scope(None);
            self.release_turn_staging_buffers();
            self.events.push(AgentEvent::Error {
                message: error.to_string(),
            });
            self.session.finish_operation(
                &provider_operation.operation_id,
                crate::session::OperationOutcome::Failed,
            )?;
            self.release_turn_concurrency();
            return Err(error);
        }
        let content = assistant.content.clone();
        if let Err(error) = self.session.append_turn(assistant.clone()) {
            self.last_error = Some(error.to_string());
            self.phase = AgentPhase::Idle;
            self.active_turn_id = None;
            self.input_port.set_scope(None);
            self.release_turn_staging_buffers();
            self.events.push(AgentEvent::Error {
                message: error.to_string(),
            });
            self.session.finish_operation(
                &provider_operation.operation_id,
                crate::session::OperationOutcome::Failed,
            )?;
            self.release_turn_concurrency();
            return Err(error.into());
        }
        self.phase = AgentPhase::Idle;
        self.active_turn_id = None;
        self.input_port.set_scope(None);
        self.release_turn_staging_buffers();
        self.pending_attachments.clear();
        self.pending_attachments.shrink_to(0);
        self.last_error = None;
        self.session.finish_operation(
            &provider_operation.operation_id,
            crate::session::OperationOutcome::Succeeded,
        )?;
        self.release_turn_concurrency();
        self.events
            .push(AgentEvent::AssistantMessage { turn_id, content });
        Ok(Some(assistant))
    }

    fn release_turn_concurrency(&mut self) {
        if let Some(governance) = self.governance.as_mut() {
            governance.release(crate::governance::ResourceKind::Concurrency, 1);
            if let Err(error) = governance.persist(&mut self.session) {
                self.last_error = Some(format!("concurrency release persistence failed: {error}"));
                self.events.push(AgentEvent::Error {
                    message: "concurrency release persistence failed".into(),
                });
            }
        }
    }

    pub(super) fn complete_with_tools<F, E>(
        &mut self,
        turn_id: &str,
        max_iterations: usize,
        is_cancelled: &F,
        provider_sink: &mut E,
    ) -> Result<crate::backend::Completion, AgentError>
    where
        F: Fn() -> bool,
        E: FnMut(ProviderEvent) -> Result<(), BackendError>,
    {
        // Clear any leftover metadata so an early error or non-standard return
        // path can never leak a previous request's metadata onto a later turn.
        self.pending_request_metadata = None;
        // ZS1-187: doom-loop counting is per turn, never across turns.
        if let Some(runtime) = self.tools.as_mut() {
            runtime.doom_loop_counts.clear();
        }
        if self
            .extensions
            .as_ref()
            .is_some_and(|runtime| runtime.has_hooks())
            && self.tools.as_ref().is_some_and(|runtime| {
                runtime.worker_binding.is_some()
                    || runtime.context.origin() == crate::tools::ToolOrigin::BlueprintWorker
            })
        {
            return Err(AgentError::InvalidTurn(
                "worker cannot execute extension hooks".into(),
            ));
        }
        let _skill_turn = self.model_skill_tools.begin_turn(
            self.turn_skills().clone(),
            self.stale_resource_skills.clone(),
        )?;
        let extension_input = if let Some(runtime) = &self.extensions {
            let turn = self
                .session
                .find_turn_view(turn_id)
                .ok_or(AgentError::NoActiveTurn)?;
            let meta = turn.metadata_cow();
            let input = if meta.as_deref().is_some_and(|m| {
                matches!(m["resource"]["kind"].as_str(), Some("template" | "skill"))
            }) {
                self.active_resource_inputs
                    .get(turn_id)
                    .map(String::as_str)
                    .unwrap_or_else(|| turn.content())
            } else {
                turn.content()
            };
            let input = input.to_owned();
            let pump = crate::input_queue::InputPump::new(
                &mut self.session,
                self.input_port.clone(),
                turn_id,
            );
            let result = runtime.input(turn_id, &input, &|| pump.poll(is_cancelled()));
            pump.finish()?;
            Some(result.map_err(extension_agent_error)?)
        } else {
            None
        };
        self.repair_input_projections()?;
        let new_gate = || {
            crate::runtime::InputBoundaryGate::new(next_id("input-boundary"))
                .and_then(|gate| gate.with_context_parent(turn_id))
                .map_err(|e| AgentError::Recovery(e.to_string()))
        };
        let mut gate = new_gate()?;
        let max_input_continuations = crate::input_queue::InputQueueLimits::default().max_pending;
        let mut input_continuations = 0;
        let mut tool_iterations = 0;
        let mut system_prompt: Option<String> = None;
        // pi: a context overflow compacts once and retries once.
        let mut force_compaction = false;
        let mut overflow_retried = false;
        for _iteration in 0..=max_iterations.saturating_add(max_input_continuations) {
            self.input_boundary(&gate, false, is_cancelled())?;
            if is_cancelled() {
                return Err(BackendError::Cancelled.into());
            }
            if let Some(governance) = self.governance.as_ref() {
                governance
                    .ensure_within_limits()
                    .map_err(|error| AgentError::Governance(error.to_string()))?;
            }
            let model_tools = self
                .backend
                .model_capabilities(self.model.as_deref())?
                .is_none_or(|capabilities| capabilities.tools);
            let mut definitions: Vec<crate::tools::ToolDefinition> = self
                .tools
                .as_ref()
                .map(|runtime| {
                    runtime
                        .registry
                        .definitions()
                        .into_iter()
                        .filter(|definition| {
                            model_tools
                                && self.turn_skills().tool_allowed(&definition.name)
                                && self
                                    .host_tool_bridge
                                    .as_ref()
                                    .is_none_or(|b| b.builtin_permitted(&definition.name))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if model_tools && let Some(bridge) = self.host_tool_bridge.as_ref() {
                for host_def in bridge.host_tool_definitions() {
                    if !definitions.iter().any(|d| d.name == host_def.name) {
                        definitions.push(host_def);
                    }
                }
            }
            let resource_text = self
                .active_resources
                .as_ref()
                .map(|snapshot| {
                    snapshot
                        .text_resources
                        .values()
                        .map(|resource| resource.content.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            if system_prompt.is_none() {
                system_prompt = Some(self.build_system_prompt(&definitions));
            }
            // Selected skill bodies travel in their user turns (below), so the
            // instructions stay byte-identical across turns for prompt caching.
            let mut instructions = format!(
                "{}{}\n{}\n",
                system_prompt.as_deref().unwrap_or_default(),
                self.turn_skills().effective_instructions(),
                resource_text,
            );
            if let Some(runtime) = &self.extensions {
                let pump = crate::input_queue::InputPump::new(
                    &mut self.session,
                    self.input_port.clone(),
                    turn_id,
                );
                let result = runtime.context(turn_id, &instructions, &|| pump.poll(is_cancelled()));
                pump.finish()?;
                instructions = result.map_err(extension_agent_error)?;
            }
            let instruction_tokens =
                u64::try_from(instructions.len().div_ceil(4)).unwrap_or(u64::MAX);
            let mut turn_budget = self.context_budget();
            turn_budget.max_tokens = turn_budget
                .max_tokens
                .checked_sub(instruction_tokens)
                .ok_or_else(|| {
                    AgentError::InvalidTurn("resource instructions exceed context budget".into())
                })?;
            let prepared = loop {
                gate.begin_prepare()
                    .map_err(|e| AgentError::Recovery(e.to_string()))?;
                let preparing = self.input_port.preparation();
                let mut prepared = self.prepare_semantic_provider_context(
                    turn_budget,
                    std::mem::take(&mut force_compaction),
                    is_cancelled,
                )?;
                // ZE-233: every template and skill turn on this branch is sent
                // expanded, so later turns and restarts see the same text.
                // Expansions are re-rendered from the current snapshot (never
                // journaled); a changed source is flagged instead of guessed.
                let current = self.resource_snapshot();
                // Provenance lives on the journaled turn; context preparation may
                // rebuild turn values, so look it up by id.
                let provenance: BTreeMap<String, Value> = self
                    .session
                    .iter_turn_views()
                    .filter_map(|turn| {
                        let meta = turn.metadata_cow()?;
                        let resource = &meta["resource"];
                        (resource["kind"] == "template" || resource["kind"] == "skill")
                            .then(|| (turn.id().to_owned(), resource.clone()))
                    })
                    .collect();
                for turn in &mut prepared.turns {
                    let Some(resource) = provenance.get(&turn.id) else {
                        continue;
                    };
                    if let Some(rendered) = self.active_resource_inputs.get(&turn.id) {
                        set_turn_text(turn, rendered.clone());
                        continue;
                    }
                    match self.prepare_resource_input(&current, &turn.content, &is_cancelled) {
                        Ok((Some(fresh), Some(rendered)))
                            if fresh["source_hash"] == resource["source_hash"] =>
                        {
                            set_turn_text(turn, rendered);
                        }
                        Err(AgentError::Backend(BackendError::Cancelled)) => {
                            return Err(BackendError::Cancelled.into());
                        }
                        _ => {
                            turn.content.push_str(
                                "\n[resource changed or unavailable since this turn; its earlier expansion is not shown]",
                            );
                        }
                    }
                }
                if let Some(input) = &extension_input
                    && let Some(turn) = prepared.turns.iter_mut().find(|turn| turn.id == turn_id)
                {
                    turn.content = input.clone();
                }
                prepared.estimate = crate::context::estimate_tokens(&prepared.turns);
                if prepared.estimate.input_tokens
                    > turn_budget.max_tokens - turn_budget.reserved_output_tokens
                {
                    return Err(AgentError::InvalidTurn(
                        "effective resource context exceeds model budget".into(),
                    ));
                }
                drop(preparing);
                gate.finish_prepare()
                    .map_err(|e| AgentError::Recovery(e.to_string()))?;
                // Only an initially empty poll may add input after preparation.
                // A committed nonempty boundary is frozen by InputQueue itself.
                if !self.input_boundary(&gate, false, is_cancelled())? {
                    break prepared;
                }
            };
            if let Some(governance) = self.governance.as_mut() {
                let mut candidate = governance.clone();
                candidate
                    .charge(
                        crate::governance::ResourceKind::InputTokens,
                        prepared
                            .estimate
                            .input_tokens
                            .saturating_add(instruction_tokens),
                    )
                    .map_err(|error| AgentError::Governance(error.to_string()))?;
                candidate
                    .persist(&mut self.session)
                    .map_err(|error| AgentError::Governance(error.to_string()))?;
                *governance = candidate;
            }
            let request = CompletionRequest::new(
                turn_id,
                &prepared.turns,
                self.model.as_deref(),
                &definitions,
            )
            .with_instructions((!instructions.is_empty()).then_some(instructions.as_str()))
            .with_attachments(&self.active_attachments);
            let request = match self.explicit_turn_output_limit(&turn_budget) {
                Some(limit) => request.with_max_output_tokens(limit),
                None => request,
            };
            let purpose = if prepared
                .turns
                .last()
                .is_some_and(|turn| turn.role == TurnRole::Tool)
            {
                crate::backend::RequestPurpose::ToolContinuation
            } else {
                crate::backend::RequestPurpose::Turn
            };
            let request_scope = self.provider_request_scope(turn_id, purpose)?;
            let deadline = self.provider_request_deadline(&request_scope);
            let session_id = self.session.session_id().to_owned();
            let pump = crate::input_queue::InputPump::new(
                &mut self.session,
                self.input_port.clone(),
                turn_id,
            );
            let mut admission_error = None;
            let mut before_send = |_kind, actual_scope: &crate::backend::RequestScope| {
                let result = pump.with_session(|session| {
                    admit_provider_send(
                        session,
                        &mut self.governance,
                        &mut self.worker_budget,
                        self.worker_admission_operation.as_deref(),
                        self.tools.as_ref(),
                        actual_scope,
                        &request_scope,
                    )
                });
                result.map_err(|error| {
                    admission_error = Some(error);
                    BackendError::AdmissionDenied("provider request denied by owner".into())
                })
            };
            let request_cancelled = || {
                pump.poll(
                    is_cancelled()
                        || self.tools.as_ref().is_some_and(|runtime| {
                            runtime.context.checked_policy_evidence().is_err()
                        }),
                )
            };
            let mut control = crate::backend::RequestControl {
                cancelled: &request_cancelled,
                deadline,
                scope: request_scope.clone(),
                before_send: &mut before_send,
            };
            let fingerprint = crate::trajectory::RequestFingerprint::new(
                &instructions,
                &definitions,
                &prepared.turns,
            );
            let input_breakdown = self.breakdown_cache.compute_cached(
                Some(&instructions),
                &definitions,
                &prepared.turns,
            );
            let started_ms = unix_time_ms();
            let mut first_token_ms = None;
            let mut phase_tracker = super::telemetry::StreamPhaseTracker::new(started_ms);
            let live_sink_ref = self.live_tool_sink.clone();
            let mut synthesized_events: Vec<super::AgentEvent> = Vec::new();
            let completion =
                self.backend
                    .complete_with_request_control(request, &mut control, &mut |event| {
                        let now = unix_time_ms();
                        if first_token_ms.is_none()
                            && matches!(
                                event,
                                ProviderEvent::TextDelta { .. }
                                    | ProviderEvent::ReasoningDelta { .. }
                                    | ProviderEvent::ToolCallDelta { .. }
                            )
                        {
                            first_token_ms = Some(now);
                        }
                        for syn in phase_tracker.observe(&event, now) {
                            let ev = match syn {
                                super::telemetry::SynthesizedReasoning::Start { block_index } => {
                                    super::AgentEvent::ReasoningStart {
                                        turn_id: turn_id.to_owned(),
                                        block_index,
                                    }
                                }
                                super::telemetry::SynthesizedReasoning::Done {
                                    block_index,
                                    text,
                                } => super::AgentEvent::ReasoningDone {
                                    turn_id: turn_id.to_owned(),
                                    block_index,
                                    text,
                                    signature: None,
                                },
                            };
                            if let Some(sink) = &live_sink_ref {
                                sink(ev);
                            } else {
                                synthesized_events.push(ev);
                            }
                        }
                        provider_sink(event)?;
                        Ok(())
                    });
            let completed_ms = unix_time_ms();
            let (phase_metrics, trailing_reasoning) = phase_tracker.finish(completed_ms);
            if let Some(super::telemetry::SynthesizedReasoning::Done { block_index, text }) =
                trailing_reasoning
            {
                let sig = completion.as_ref().ok().and_then(|c| {
                    c.annotations.iter().find_map(|ann| {
                        (ann.get("type").and_then(Value::as_str) == Some("reasoning"))
                            .then(|| {
                                ann.get("signature")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)
                            })
                            .flatten()
                    })
                });
                let ev = super::AgentEvent::ReasoningDone {
                    turn_id: turn_id.to_owned(),
                    block_index,
                    text,
                    signature: sig,
                };
                if let Some(sink) = &live_sink_ref {
                    sink(ev);
                } else {
                    synthesized_events.push(ev);
                }
            }
            for ev in synthesized_events {
                self.events.push(ev);
            }
            let timing = crate::trajectory::RequestTiming {
                started_ms,
                first_token_ms,
                completed_ms,
            };
            let model_label = completion
                .as_ref()
                .ok()
                .and_then(|c| c.model.clone())
                .or_else(|| self.model.clone())
                .unwrap_or_else(|| "unknown".into());
            let provider_label = self
                .host_overrides
                .provider_id
                .clone()
                .unwrap_or_else(|| self.backend.name().to_owned());
            let reasoning_level = self.host_overrides.reasoning_level.clone();
            let telemetry_ev = match &completion {
                Ok(c) => super::telemetry::ModelRequestTelemetry::for_success(
                    turn_id,
                    provider_label.clone(),
                    model_label.clone(),
                    reasoning_level.clone(),
                    "primary",
                    tool_iterations as u32,
                    u32::from(overflow_retried),
                    c.stop_reason,
                    c.usage,
                    phase_metrics,
                    input_breakdown,
                ),
                Err(err) => super::telemetry::ModelRequestTelemetry::for_error(
                    turn_id,
                    provider_label.clone(),
                    model_label.clone(),
                    reasoning_level,
                    "primary",
                    tool_iterations as u32,
                    u32::from(overflow_retried),
                    matches!(err, BackendError::ContextOverflow { .. }),
                    err.code(),
                    matches!(
                        err,
                        BackendError::StreamTransient { .. }
                            | BackendError::Transport(_)
                            | BackendError::DeadlineExceeded
                            | BackendError::HeaderTimeout(_)
                            | BackendError::HttpStatus {
                                status: 429 | 500..=599,
                                ..
                            }
                    ),
                    phase_metrics,
                    input_breakdown,
                ),
            };
            super::emit_tool_event(
                &mut self.events,
                self.live_tool_sink.as_ref(),
                super::AgentEvent::ModelUsage {
                    telemetry: Box::new(telemetry_ev),
                },
            );
            let previous = self
                .last_request_fingerprint
                .as_ref()
                .filter(|(owner, _)| *owner == session_id)
                .map(|(_, fingerprint)| fingerprint);
            let mut request_metadata = serde_json::json!({
                crate::trajectory::REQUEST_METADATA_KEY: fingerprint.metadata(previous, timing),
            });
            if let Some(usage) = completion.as_ref().ok().and_then(|c| c.usage) {
                request_metadata["usage"] = serde_json::json!(usage);
            }
            // Only a request the provider answered can have warmed its cache.
            if completion.is_ok() {
                self.last_request_fingerprint = Some((session_id, fingerprint));
            }
            pump.finish()?;
            if let Ok(c) = &completion
                && let Some(usage) = c.usage
            {
                let cwd = self
                    .tools
                    .as_ref()
                    .map(|r| r.context.workspace_root().to_path_buf())
                    .unwrap_or_else(|| {
                        std::path::PathBuf::from(self.session.header().cwd.as_str())
                    });
                let sid = self.session.session_id();
                let _ = self
                    .usage_ledger
                    .record_turn(&crate::usage_ledger::UsageTurnRecord {
                        session_id: sid,
                        cwd: &cwd,
                        provider: &provider_label,
                        model: &model_label,
                        started_ms,
                        completed_ms,
                        usage,
                    });
            }
            if let Some(error) = admission_error {
                return Err(error);
            }
            let mut completion = match completion {
                Err(BackendError::ContextOverflow { ref message })
                    if self.compaction.enabled && !overflow_retried =>
                {
                    let attempted = prepared
                        .estimate
                        .input_tokens
                        .saturating_add(instruction_tokens);
                    self.adapt_context_window_from_overflow(message, attempted)?;
                    overflow_retried = true;
                    force_compaction = true;
                    gate = new_gate()?;
                    continue;
                }
                completion => completion.map_err(AgentError::from)?,
            };
            overflow_retried = false;
            if let Some(usage) = completion.usage {
                self.adapt_context_window_from_usage(usage.input_tokens)?;
            }
            if let Some(usage) = completion.usage
                && let Some(governance) = self.governance.as_mut()
            {
                governance
                    .charge(
                        crate::governance::ResourceKind::OutputTokens,
                        usage.output_tokens,
                    )
                    .and_then(|_| governance.persist(&mut self.session))
                    .map_err(|error| AgentError::Governance(error.to_string()))?;
            }
            if is_cancelled() {
                return Err(BackendError::Cancelled.into());
            }
            if let Some(refusal) = &completion.refusal {
                // A refusal is terminal even if a malformed/custom backend
                // bundles function calls with it.
                completion.tool_calls.clear();
                if completion.content.trim().is_empty() {
                    completion.content = refusal.clone();
                }
                self.pending_request_metadata =
                    Some(request_metadata[crate::trajectory::REQUEST_METADATA_KEY].take());
                return Ok(completion);
            }
            if completion.tool_calls.is_empty() {
                self.input_port
                    .service(&mut self.session, turn_id, is_cancelled())
                    .map_err(|e| AgentError::Recovery(e.to_string()))?;
                if is_cancelled() {
                    return Err(BackendError::Cancelled.into());
                }
                let mut queue =
                    crate::input_queue::InputQueue::recover(&self.session, Default::default())
                        .map_err(|e| AgentError::Recovery(e.to_string()))?;
                if !queue.has_pending() {
                    // ZE-210 & Issue #24: after tools ran, an empty or
                    // reasoning-only final answer ends the turn normally (pi
                    // parity). On turn 0, a length-truncated reasoning turn
                    // (`StopReason::Length` with reasoning tokens or a
                    // non-empty reasoning annotation) is a valid truncated
                    // completion rather than a server `EmptyResponse`; an
                    // ordinary `Stop` without visible text still fails.
                    let length_truncated_reasoning = completion.stop_reason
                        == crate::backend::StopReason::Length
                        && (completion
                            .usage
                            .is_some_and(|usage| usage.reasoning_tokens > 0)
                            || completion.annotations.iter().any(|annotation| {
                                annotation["type"] == "reasoning"
                                    && annotation["text"]
                                        .as_str()
                                        .is_some_and(|text| !text.trim().is_empty())
                            }));
                    if tool_iterations == 0
                        && completion.content.trim().is_empty()
                        && !length_truncated_reasoning
                    {
                        return Err(BackendError::EmptyResponse.into());
                    }
                    self.pending_request_metadata =
                        Some(request_metadata[crate::trajectory::REQUEST_METADATA_KEY].take());
                    return Ok(completion);
                }
                if input_continuations == max_input_continuations {
                    return Err(AgentError::InvalidTurn(
                        "input continuation limit reached; remaining IDs stay received".into(),
                    ));
                }
                input_continuations += 1;
                let mut assistant = Turn::with_parent(
                    next_id("assistant-input-boundary"),
                    turn_id,
                    TurnRole::Assistant,
                    &completion.content,
                );
                let mut metadata = serde_json::json!({"input_boundary_completion": true, "annotations": completion.annotations, "model": completion.model});
                merge_object(&mut metadata, request_metadata);
                assistant.metadata = Some(metadata);
                self.session.append_turn(assistant)?;
                gate = new_gate()?;
                if is_cancelled() {
                    gate.cancel();
                    return Err(BackendError::Cancelled.into());
                }
                // Freeze this owner's already-drained stop snapshot. A later
                // cancel ticket is not acknowledged until the next poll and
                // cannot erase the decision after the assistant was persisted.
                let boundary = gate
                    .boundary(true)
                    .map_err(|e| AgentError::Recovery(e.to_string()))?;
                queue
                    .apply_boundary(&mut self.session, &boundary)
                    .map_err(|e| AgentError::Recovery(e.to_string()))?;
                queue
                    .repair_projections(&mut self.session)
                    .map_err(|e| AgentError::Recovery(e.to_string()))?;
                continue;
            }
            if tool_iterations == max_iterations {
                return Err(AgentError::ToolLoopLimit(max_iterations));
            }
            tool_iterations += 1;
            if self.tools.is_none() {
                return Err(AgentError::InvalidTurn(
                    "provider requested tools but no tool registry is configured".into(),
                ));
            }
            let malformed = completion.malformed_tool_call_errors();
            let mut calls = completion.tool_calls;
            validate_provider_calls(&calls, self.session.iter_turn_views(), turn_id)?;
            // Oversized calls fail on their own with an error result; their
            // arguments are not persisted so the journal record stays bounded.
            let over_budget = over_budget_calls(&calls);
            for call in &mut calls {
                if over_budget.contains_key(&call.id) || malformed.contains_key(&call.id) {
                    call.arguments = Value::Object(serde_json::Map::new());
                }
            }
            // Refused calls are never dispatched; each receives a structured
            // tool error result so the model can self-correct on the next turn.
            let mut refused: std::collections::BTreeMap<
                String,
                (crate::tools::ToolErrorCode, String),
            > = over_budget
                .iter()
                .map(|(id, message)| {
                    (
                        id.clone(),
                        (crate::tools::ToolErrorCode::LimitExceeded, message.clone()),
                    )
                })
                .collect();
            for (id, error) in &malformed {
                refused.entry(id.clone()).or_insert_with(|| {
                    (
                        crate::tools::ToolErrorCode::InvalidArguments,
                        format!(
                            "malformed tool call arguments JSON ({error}); this tool call was \
                             not executed. Retry with valid JSON object arguments"
                        ),
                    )
                });
            }
            if completion.stop_reason == crate::backend::StopReason::Length {
                for call in &calls {
                    refused.entry(call.id.clone()).or_insert_with(|| {
                        (
                            crate::tools::ToolErrorCode::LimitExceeded,
                            "output token limit reached; this tool call was cut off and was not \
                             executed. Retry with a shorter response"
                                .to_owned(),
                        )
                    });
                }
            }
            let evidence = self.tool_execution_evidence()?;
            let call_metadata = calls
                .iter()
                .map(|call| {
                    let mut metadata = serde_json::json!({
                        "id": call.id,
                        "name": call.name,
                        "arguments": call.arguments,
                        "execution": evidence,
                        "policy_digest": evidence.policy_digest,
                        "worker_binding": evidence.worker_binding,
                    });
                    if over_budget.contains_key(&call.id) || malformed.contains_key(&call.id) {
                        metadata["arguments_omitted"] = Value::Bool(true);
                    }
                    if malformed.contains_key(&call.id) {
                        metadata["malformed_arguments"] = Value::Bool(true);
                    }
                    metadata
                })
                .collect::<Vec<_>>();
            let mut assistant_call = Turn::with_parent(
                next_id("assistant-tool-call"),
                turn_id,
                TurnRole::Assistant,
                completion.content,
            );
            let mut metadata = serde_json::json!({ "tool_calls": call_metadata, "annotations": completion.annotations, "model": completion.model });
            // Real usage anchors the next compaction check (pi); the request
            // record feeds the trajectory view.
            merge_object(&mut metadata, request_metadata);
            assistant_call.metadata = Some(metadata);
            self.session.append_turn(assistant_call)?;
            gate = new_gate()?;
            let batch_ids: Vec<_> = calls.iter().map(|call| call.id.clone()).collect();
            gate.begin_tool_batch(&batch_ids)
                .map_err(|e| AgentError::Recovery(e.to_string()))?;
            let concurrency = if refused.is_empty() {
                self.parallel_tool_concurrency(&calls)
            } else {
                1
            };
            if concurrency > 1 {
                self.invoke_parallel_tools(turn_id, &calls, &evidence, concurrency, is_cancelled)?;
                for id in &batch_ids {
                    gate.tool_completed(id)
                        .map_err(|e| AgentError::Recovery(e.to_string()))?;
                }
                continue;
            }
            let mut stop = None;
            for call in calls {
                emit_tool_event(
                    &mut self.events,
                    self.live_tool_sink.as_ref(),
                    AgentEvent::ToolCall {
                        turn_id: turn_id.to_owned(),
                        call_id: call.id.clone(),
                        tool: call.name.clone(),
                    },
                );
                let operation_id = tool_operation_id(turn_id, &call.id);
                self.session
                    .begin_operation(&crate::session::InterruptedOperation {
                        operation_id: operation_id.clone(),
                        kind: crate::session::OperationKind::Tool,
                        turn_id: turn_id.to_owned(),
                        retry_requires_confirmation: true,
                    })?;
                let mut evidence = evidence.clone();
                let invocation = if stop.is_some() || is_cancelled() {
                    tool_failure(
                        &call,
                        crate::tools::ToolErrorCode::Cancelled,
                        "call was not executed because the turn stopped",
                        ToolInvocationOutcome::Cancelled,
                    )
                } else if let Some((code, message)) = refused.get(&call.id) {
                    tool_failure(&call, *code, message, ToolInvocationOutcome::Failed)
                } else {
                    match self.invoke_tool(
                        turn_id,
                        &call,
                        &operation_id,
                        &mut evidence,
                        is_cancelled,
                    ) {
                        Ok(invocation) => invocation,
                        Err(error) => {
                            // No handler is entered on these pre-dispatch errors.
                            let result = tool_failure(
                                &call,
                                crate::tools::ToolErrorCode::Internal,
                                &error.to_string(),
                                ToolInvocationOutcome::Failed,
                            );
                            stop = Some(error);
                            result
                        }
                    }
                };
                self.persist_tool_invocation(
                    turn_id,
                    &call,
                    &operation_id,
                    &evidence,
                    &invocation,
                )?;
                match invocation.outcome {
                    ToolInvocationOutcome::Cancelled if stop.is_none() => {
                        stop = Some(BackendError::Cancelled.into());
                    }
                    ToolInvocationOutcome::UnknownOutcome if stop.is_none() => {
                        stop = Some(AgentError::Recovery(format!(
                            "unknown_outcome for {operation_id}; explicit retry or abandon required"
                        )));
                    }
                    _ => {}
                }
            }
            if let Some(error) = stop {
                gate.cancel();
                return Err(error);
            }
            for id in &batch_ids {
                gate.tool_completed(id)
                    .map_err(|e| AgentError::Recovery(e.to_string()))?;
            }
        }
        Err(AgentError::ToolLoopLimit(max_iterations))
    }

    /// Validate the latest semantic checkpoint against the complete ancestry.
    /// Old digest markers remain readable journal data; provider preparation
    /// uses full history when no semantic checkpoint has been committed.
    pub(super) fn context_source_for_provider(&self) -> Result<Vec<Turn>, AgentError> {
        let budget = crate::context::ContextBudget {
            max_tokens: u64::MAX,
            reserved_output_tokens: 0,
        };
        if let Some(checkpoint) = self.session.latest_semantic_checkpoint(budget)? {
            return crate::context::restore_semantic_checkpoint(
                &self.selected_history()?,
                &checkpoint,
                self.session.session_id(),
                &self.session.selected_tree_branch(),
                budget,
            )
            .map_err(|e| AgentError::Recovery(e.to_string()));
        }
        let mut history = self.selected_history()?;
        if let Some(summary) = self.session.latest_hydrated_compaction_summary() {
            let insert_at = history
                .iter()
                .position(|t| t.role != TurnRole::System)
                .unwrap_or(history.len());
            let mut turn = Turn::new(
                "hydrated-compaction-summary",
                TurnRole::System,
                format!("Prior conversation compaction summary:\n{summary}"),
            );
            turn.metadata = Some(serde_json::json!({ "hydrated_compaction": true }));
            history.insert(insert_at, turn);
        }
        Ok(history)
    }

    /// Admit and, when accepted, immediately run one turn.
    pub fn process(&mut self, request: TurnInputRequest) -> Result<ProcessResult, AgentError> {
        self.process_with_cancel(request, || false)
    }

    /// Admit and run a turn with a cooperative cancellation predicate.
    pub fn process_with_cancel<F>(
        &mut self,
        request: TurnInputRequest,
        is_cancelled: F,
    ) -> Result<ProcessResult, AgentError>
    where
        F: Fn() -> bool,
    {
        self.process_with_cancel_and_events(request, is_cancelled, &mut |_| Ok(()))
    }

    pub fn process_with_cancel_and_events<F, E>(
        &mut self,
        request: TurnInputRequest,
        is_cancelled: F,
        provider_sink: &mut E,
    ) -> Result<ProcessResult, AgentError>
    where
        F: Fn() -> bool,
        E: FnMut(ProviderEvent) -> Result<(), BackendError>,
    {
        let submission = self.submit_with_cancel(request, &is_cancelled)?;
        if submission.accepted() {
            let assistant =
                self.run_active_turn_cancelable_with_events(is_cancelled, provider_sink)?;
            Ok(ProcessResult {
                submission,
                assistant,
                #[cfg(feature = "remote")]
                worker_history_evidence: None,
            })
        } else {
            Ok(ProcessResult {
                submission,
                assistant: None,
                #[cfg(feature = "remote")]
                worker_history_evidence: None,
            })
        }
    }

    /// Execute the portable live-steer fallback after the host has cancelled
    /// and joined the superseded provider request. The new durable user turn
    /// points at the old turn and is admitted exactly once.
    pub fn process_steer_reissue_with_events<F, E>(
        &mut self,
        message: String,
        superseded_turn_id: &str,
        is_cancelled: F,
        provider_sink: &mut E,
    ) -> Result<ProcessResult, AgentError>
    where
        F: Fn() -> bool,
        E: FnMut(ProviderEvent) -> Result<(), BackendError>,
    {
        let submission = self.start_reissued(message, superseded_turn_id, &is_cancelled)?;
        let assistant = self.run_active_turn_cancelable_with_events(is_cancelled, provider_sink)?;
        Ok(ProcessResult {
            submission,
            assistant,
            #[cfg(feature = "remote")]
            worker_history_evidence: None,
        })
    }

    pub fn start_steer_reissue(
        &mut self,
        message: String,
        superseded_turn_id: &str,
    ) -> Result<TurnSubmission, AgentError> {
        self.start_reissued(message, superseded_turn_id, &|| false)
    }

    pub fn start_steer_reissue_with_cancel(
        &mut self,
        message: String,
        superseded_turn_id: &str,
        cancelled: impl Fn() -> bool,
    ) -> Result<TurnSubmission, AgentError> {
        self.start_reissued(message, superseded_turn_id, &cancelled)
    }
}

pub(super) fn admit_provider_send(
    session: &mut SessionStore,
    governance: &mut Option<crate::governance::BudgetLedger>,
    worker_budget: &mut Option<crate::governance::WorkerBudgetLedger>,
    worker_admission: Option<&str>,
    runtime: Option<&ToolRuntime>,
    scope: &crate::backend::RequestScope,
    expected: &crate::backend::RequestScope,
) -> Result<(), AgentError> {
    if scope != expected || session.session_id() != scope.session_id {
        return Err(AgentError::Recovery(
            "provider request scope changed after preparation".into(),
        ));
    }
    let gate = runtime
        .map(|runtime| runtime.context.checked_policy_evidence())
        .transpose()
        .map_err(AgentError::Tool)?
        .flatten();
    // Correlation metadata alone is not a worker grant. Only the compiled,
    // live gate can bind a request to the worker's policy and lease.
    let binding = gate
        .as_ref()
        .and_then(|_| runtime.and_then(|runtime| runtime.worker_binding.as_ref()));
    match (binding, gate.as_ref()) {
        (Some(binding), Some(gate)) => {
            validate_worker_gate_binding(binding, gate)?;
            if scope.policy_digest.as_deref() != Some(binding.policy_digest.as_str())
                || scope.lease_id.as_deref() != Some(binding.lease_id.as_str())
            {
                return Err(AgentError::Recovery("provider worker scope changed".into()));
            }
        }
        (None, None) if scope.policy_digest.is_none() && scope.lease_id.is_none() => {}
        _ => {
            return Err(AgentError::InvalidTurn(
                "provider request has no live worker grant".into(),
            ));
        }
    }
    let mut candidate = governance.clone();
    if let Some(ledger) = candidate.as_mut() {
        ledger
            .ensure_within_limits()
            .and_then(|_| ledger.charge(crate::governance::ResourceKind::NetworkRequests, 1))
            .map_err(|error| AgentError::Governance(error.to_string()))?;
    }
    if let Some(binding) = binding {
        let ledger = worker_budget.as_mut().ok_or_else(|| {
            AgentError::Governance("provider worker budget is unavailable".into())
        })?;
        let now_ms = unix_time_ms();
        ledger
            .active_lease(
                &binding.lease_id,
                &binding.policy_digest,
                &binding.item_id,
                now_ms,
            )
            .map_err(|error| AgentError::Governance(error.to_string()))?;
        let admission = worker_admission.ok_or_else(|| {
            AgentError::Governance("provider worker admission is unavailable".into())
        })?;
        ledger
            .charge_provider_request(session, admission, &binding.lease_id, now_ms)
            .map_err(|error| AgentError::Governance(error.to_string()))?;
    }
    if let Some(ledger) = candidate.as_mut() {
        ledger
            .persist(session)
            .map_err(|error| AgentError::Governance(error.to_string()))?;
    }
    *governance = candidate;
    Ok(())
}

pub(super) fn merge_object(target: &mut Value, source: Value) {
    if let (Some(target), Value::Object(source)) = (target.as_object_mut(), source) {
        target.extend(source);
    }
}

pub(super) fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

pub(super) fn validate_worker_gate_binding(
    binding: &WorkerExecutionBinding,
    gate: &crate::tools::PolicyEvidence,
) -> Result<(), AgentError> {
    binding.validate()?;
    if binding.policy_digest != gate.policy_digest
        || binding.blueprint_sha256 != gate.blueprint_digest
        || binding.item_id != gate.item_id
        || binding.lease_id != gate.lease_id
        || binding.expires_at_ms != gate.expires_at_ms
        || !gate.prohibition_gate_enforced
    {
        return Err(AgentError::InvalidTurn(
            "worker binding does not match the compiled prohibition gate".into(),
        ));
    }
    Ok(())
}

pub(super) fn approval_request_id(
    session_id: &str,
    turn_id: &str,
    call_id: &str,
    policy_digest: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let encoded = serde_json::to_vec(&(session_id, turn_id, call_id, policy_digest))
        .expect("string tuple serializes");
    format!("approval-{:x}", Sha256::digest(encoded))
}

fn provider_idempotency_key(turn_id: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("provider-{:x}", Sha256::digest(turn_id.as_bytes()))
}

pub(super) fn next_id(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}",
        unix_time_ms(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    )
}

/// Replace a turn's text everywhere the encoders read it: the plain content and
/// the text part of its ordered stored content (which is protocol authority).
fn set_turn_text(turn: &mut Turn, text: String) {
    if let Some(parts) = turn
        .metadata
        .as_mut()
        .and_then(|metadata| metadata.get_mut(content::STORED_CONTENT_FIELD))
        .and_then(|stored| stored.get_mut("parts"))
        .and_then(Value::as_array_mut)
        && let Some(part) = parts.iter_mut().find(|part| part["type"] == "text")
    {
        part["text"] = Value::String(text.clone());
    }
    turn.content = text;
}
