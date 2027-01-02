//! Parallel and sequential tool batch execution, approval gates, doom-loop guards, and persistence.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::session_ops::{
    begin_output_capture, persist_output_capture, tool_failure, tool_operation_id,
};
use super::turn_loop::{approval_request_id, next_id, validate_worker_gate_binding};
use super::{
    Agent, AgentError, AgentEvent, AgentPhase, DOOM_LOOP_THRESHOLD, PreparedTool,
    ToolExecutionEvidence, ToolInvocation, ToolInvocationOutcome, Turn, TurnRole, emit_tool_event,
    publish_output_progress,
};
use crate::{
    approval::{ApprovalDecision, ApprovalError, ApprovalRequest},
    backend::BackendError,
    tools::ToolContext,
};

impl Agent {
    /// Force whole-batch serialization even for otherwise parallel read tools.
    pub fn set_tool_batch_sequential(&mut self, sequential: bool) -> Result<(), AgentError> {
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        let runtime = self.tools.as_mut().ok_or_else(|| {
            AgentError::InvalidTurn("tool execution requires a configured registry".into())
        })?;
        runtime.sequential = sequential;
        Ok(())
    }

    pub(super) fn parallel_tool_concurrency(&self, calls: &[crate::tools::ToolCall]) -> usize {
        let Some(runtime) = self.tools.as_ref() else {
            return 1;
        };
        if self.extensions.as_ref().is_some_and(|runtime| {
            runtime.has_hook(crate::extension_runtime::HookKind::BeforeTool)
                || runtime.has_hook(crate::extension_runtime::HookKind::AfterTool)
        }) || runtime.sequential
            || calls.iter().any(|call| {
                runtime.registry.execution_mode(&call.name)
                    != crate::tools::ToolExecutionMode::Parallel
            })
        {
            return 1;
        }
        // The model request has finished; reuse its active-turn slot and
        // reserve only extra workers against the same durable governance owner.
        let available = self.governance.as_ref().map_or(
            crate::governance::ResourceLimits::default().max_concurrency,
            |ledger| {
                ledger
                    .limits()
                    .max_concurrency
                    .saturating_sub(ledger.usage().concurrency)
                    .saturating_add(1)
            },
        );
        calls
            .len()
            .min(crate::tool_runtime::MAX_BATCH_CALLS)
            .min(available as usize)
    }

    pub(super) fn invoke_parallel_tools<F: Fn() -> bool>(
        &mut self,
        turn_id: &str,
        calls: &[crate::tools::ToolCall],
        evidence: &ToolExecutionEvidence,
        concurrency: usize,
        is_cancelled: &F,
    ) -> Result<(), AgentError> {
        use crate::tool_runtime::{ToolBatchDecision, ToolBatchOptions, execute_tool_batch};
        use crate::tools::{ToolErrorCode, ToolResult};
        let runtime = self.tools.as_ref().expect("configured registry");
        let registry = runtime.registry.clone();
        let context = runtime.context.clone();
        let policy = runtime.policy;
        let extra = concurrency.saturating_sub(1) as u64;
        if let Some(ledger) = self.governance.as_mut() {
            ledger
                .charge(crate::governance::ResourceKind::Concurrency, extra)
                .map_err(|e| AgentError::Governance(e.to_string()))?;
        }
        // No early return between a successful reservation and its release.
        // All executor threads are joined before this closure can finish.
        let result = (|| {
            if let Some(ledger) = self.governance.as_mut() {
                ledger
                    .persist(&mut self.session)
                    .map_err(|e| AgentError::Governance(e.to_string()))?;
            }
            let mut evidence = vec![evidence.clone(); calls.len()];
            let operations: Vec<_> = calls
                .iter()
                .map(|call| tool_operation_id(turn_id, &call.id))
                .collect();
            let mut rejected: Vec<Option<ToolInvocation>> =
                (0..calls.len()).map(|_| None).collect();
            for (call, operation_id) in calls.iter().zip(&operations) {
                emit_tool_event(
                    &mut self.events,
                    self.live_tool_sink.as_ref(),
                    AgentEvent::ToolCall {
                        turn_id: turn_id.to_owned(),
                        call_id: call.id.clone(),
                        tool: call.name.clone(),
                    },
                );
                self.session
                    .begin_operation(&crate::session::InterruptedOperation {
                        operation_id: operation_id.clone(),
                        kind: crate::session::OperationKind::Tool,
                        turn_id: turn_id.to_owned(),
                        retry_requires_confirmation: true,
                    })?;
            }
            let halted = std::cell::Cell::new(false);
            let mut preparation_error = None;
            let owner = std::cell::RefCell::new(&mut *self);
            let input_failure = std::cell::RefCell::new(None);
            let batch = execute_tool_batch(
                &registry,
                &context,
                policy,
                calls,
                ToolBatchOptions {
                    max_concurrency: concurrency,
                    ..Default::default()
                },
                &|| {
                    let cancelled = halted.get() || is_cancelled();
                    if let Ok(mut agent) = owner.try_borrow_mut() {
                        let port = agent.input_port.clone();
                        if let Err(error) = port.service(&mut agent.session, turn_id, cancelled) {
                            *input_failure.borrow_mut() = Some(error.to_string());
                            halted.set(true);
                        }
                    }
                    cancelled || halted.get()
                },
                &mut |call| {
                    let index = calls
                        .iter()
                        .position(|item| item.id == call.id)
                        .expect("source call");
                    let prepared = owner.borrow_mut().prepare_tool(
                        turn_id,
                        call,
                        &operations[index],
                        &mut evidence[index],
                        is_cancelled,
                    );
                    let invocation = match prepared {
                        Ok(PreparedTool::Execute(decision)) => return decision,
                        Ok(PreparedTool::Rejected(invocation)) => invocation,
                        Err(error) => {
                            let invocation = tool_failure(
                                call,
                                ToolErrorCode::Internal,
                                &error.to_string(),
                                ToolInvocationOutcome::Failed,
                            );
                            preparation_error = Some(error);
                            halted.set(true);
                            invocation
                        }
                    };
                    if invocation.outcome == ToolInvocationOutcome::Cancelled {
                        halted.set(true);
                    }
                    let ToolResult::Error { error, .. } = &invocation.result else {
                        unreachable!("rejection result")
                    };
                    let decision = ToolBatchDecision::Reject(error.clone());
                    rejected[index] = Some(invocation);
                    decision
                },
            )
            .map_err(|error| AgentError::InvalidTurn(error.to_string()))?;
            let mut stop =
                preparation_error.or_else(|| input_failure.into_inner().map(AgentError::Recovery));
            for (index, (call, raw)) in calls.iter().zip(batch.results).enumerate() {
                let invocation = rejected[index].take().unwrap_or_else(|| {
                    Self::finish_tool_result(
                        &context,
                        call,
                        registry.definition(&call.name).map(|d| d.side_effect),
                        raw,
                    )
                });
                self.persist_tool_invocation(
                    turn_id,
                    call,
                    &operations[index],
                    &evidence[index],
                    &invocation,
                )?;
                if stop.is_none() {
                    stop = match invocation.outcome {
                        ToolInvocationOutcome::Cancelled => Some(BackendError::Cancelled.into()),
                        ToolInvocationOutcome::UnknownOutcome => {
                            Some(AgentError::Recovery(format!(
                                "unknown_outcome for {}; explicit retry or abandon required",
                                operations[index]
                            )))
                        }
                        _ => None,
                    };
                }
            }
            stop.map_or(Ok(()), Err)
        })();
        let released = if let Some(ledger) = self.governance.as_mut() {
            ledger.release(crate::governance::ResourceKind::Concurrency, extra);
            ledger
                .persist(&mut self.session)
                .map_err(|e| AgentError::Governance(e.to_string()))
        } else {
            Ok(())
        };
        result.and(released)
    }

    pub(super) fn tool_execution_evidence(&self) -> Result<ToolExecutionEvidence, AgentError> {
        use sha2::{Digest, Sha256};
        let runtime = self.tools.as_ref().ok_or_else(|| {
            AgentError::InvalidTurn("tool execution requires a configured registry".into())
        })?;
        let snapshot = serde_json::json!({
            "workspace": runtime.context.workspace_root(),
            "workspace_writes": runtime.policy.allows(crate::tools::ToolSideEffect::WorkspaceWrite),
            "command_execution": runtime.policy.allows(crate::tools::ToolSideEffect::CommandExecution),
            "approval": runtime.approval_policy,
            "tools": runtime.registry.definitions().into_iter()
                .filter(|definition| self.turn_skills().tool_allowed(&definition.name)).collect::<Vec<_>>(),
        });
        let approval_policy_digest = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&snapshot)
                    .map_err(|error| AgentError::InvalidTurn(error.to_string()))?
            )
        );
        let gate = runtime.context.policy_evidence();
        Ok(ToolExecutionEvidence {
            origin: if runtime.worker_binding.is_some()
                || runtime.context.origin() == crate::tools::ToolOrigin::BlueprintWorker
            {
                "blueprint_worker"
            } else {
                "agent_tool"
            },
            policy_digest: gate.as_ref().map_or_else(
                || {
                    runtime.worker_binding.as_ref().map_or_else(
                        || approval_policy_digest.clone(),
                        |binding| binding.policy_digest.clone(),
                    )
                },
                |gate| gate.policy_digest.clone(),
            ),
            approval_policy_digest,
            worker_binding: runtime.worker_binding.clone(),
            // Correlation is not proof that a prohibition owner ran.
            prohibition_gate_enforced: false,
        })
    }

    fn prepare_tool<F: Fn() -> bool>(
        &mut self,
        turn_id: &str,
        call: &crate::tools::ToolCall,
        operation_id: &str,
        evidence: &mut ToolExecutionEvidence,
        is_cancelled: &F,
    ) -> Result<PreparedTool, AgentError> {
        use crate::tools::{ToolErrorCode, ToolSideEffect};
        let skill_allowed = self.turn_skills().tool_allowed(&call.name);
        let runtime = self
            .tools
            .as_mut()
            .expect("registry checked before call admission");
        let Some(definition) = runtime.registry.definition(&call.name).cloned() else {
            return Ok(PreparedTool::Rejected(tool_failure(
                call,
                ToolErrorCode::UnknownTool,
                "provider requested an unregistered tool",
                ToolInvocationOutcome::Denied,
            )));
        };
        if !skill_allowed {
            return Ok(PreparedTool::Rejected(tool_failure(
                call,
                ToolErrorCode::PolicyDenied,
                "tool denied by skill policy",
                ToolInvocationOutcome::Denied,
            )));
        }
        // ZS1-187: a model that repeats the same call with the same arguments
        // is stuck; deny the excess repetitions with a stable reason instead
        // of letting the turn burn its whole iteration budget.
        {
            let signature = format!(
                "{}\u{0}{}",
                call.name,
                serde_json::to_string(&call.arguments).unwrap_or_default()
            );
            let count = runtime
                .doom_loop_counts
                .entry(signature)
                .and_modify(|count| *count += 1)
                .or_insert(1);
            if *count > DOOM_LOOP_THRESHOLD {
                return Ok(PreparedTool::Rejected(tool_failure(
                    call,
                    ToolErrorCode::PolicyDenied,
                    "doom_loop: repeated identical tool call in this turn",
                    ToolInvocationOutcome::Denied,
                )));
            }
        }
        if let Some(binding) = &runtime.worker_binding {
            binding.validate()?;
        }
        let gate = match runtime.context.check_call_gate(
            &call.name,
            definition.side_effect,
            call.arguments
                .as_object()
                .expect("validated call arguments"),
        ) {
            Ok(gate) => gate,
            Err(error) => {
                return Ok(PreparedTool::Rejected(tool_failure(
                    call,
                    error.code(),
                    &error.to_string(),
                    ToolInvocationOutcome::Denied,
                )));
            }
        };
        let worker_preflight = match (&runtime.worker_binding, &gate) {
            (Some(binding), Some(gate)) => {
                validate_worker_gate_binding(binding, gate)?;
                true
            }
            (_, None) => false,
            _ => {
                return Ok(PreparedTool::Rejected(tool_failure(
                    call,
                    ToolErrorCode::PolicyDenied,
                    "worker binding and prohibition gate must both be present",
                    ToolInvocationOutcome::Denied,
                )));
            }
        };
        evidence.prohibition_gate_enforced = worker_preflight;
        let approval_source = if let Some(perms) = self.runtime_permissions.as_ref() {
            if perms.is_denied(definition.side_effect) {
                Some((ApprovalDecision::Deny, "runtime_permission_mode_plan"))
            } else if !runtime.policy.allows(definition.side_effect) {
                Some((ApprovalDecision::Deny, "side_effect_denied"))
            } else if perms.is_granted(&call.name, definition.side_effect) {
                Some((ApprovalDecision::Allow, "runtime_permission_mode"))
            } else {
                runtime.approval_policy.decide_after_preflight_source(
                    definition.side_effect,
                    &call.name,
                    worker_preflight,
                )
            }
        } else if runtime.policy.allows(definition.side_effect) {
            runtime.approval_policy.decide_after_preflight_source(
                definition.side_effect,
                &call.name,
                worker_preflight,
            )
        } else {
            Some((ApprovalDecision::Deny, "side_effect_denied"))
        };
        let approval = approval_source.map(|(decision, _)| decision);
        // A policy that decides on its own never reaches a host, so without
        // this record the journal cannot say why the side effect ran.  The
        // worker-preflight allow is left out: it already writes the
        // `approval_resolved` record that names its gate digest.
        if let Some((decision, source)) = approval_source
            && source != crate::approval::WORKER_PREFLIGHT_SOURCE
        {
            self.session.append_event(serde_json::json!({
                "type": "authorization_decided",
                "turn_id": turn_id,
                "call_id": call.id,
                "tool": call.name,
                "side_effect": definition.side_effect,
                "origin": runtime.context.origin(),
                "policy_digest": evidence.policy_digest,
                "decision": decision,
                "source": source,
            }))?;
        }
        if approval == Some(ApprovalDecision::Deny) {
            return Ok(PreparedTool::Rejected(tool_failure(
                call,
                ToolErrorCode::PolicyDenied,
                "tool approval denied",
                ToolInvocationOutcome::Denied,
            )));
        }
        let mut approved_preview = None;
        if approval.is_none() {
            let preview = match runtime.registry.approval_preview(&runtime.context, call) {
                Ok(preview) => preview,
                Err(error) => {
                    return Ok(PreparedTool::Rejected(tool_failure(
                        call,
                        error.code(),
                        &format!("tool preview failed: {error}"),
                        ToolInvocationOutcome::Failed,
                    )));
                }
            };
            let request = ApprovalRequest {
                request_id: approval_request_id(
                    self.session.session_id(),
                    turn_id,
                    &call.id,
                    &evidence.policy_digest,
                ),
                turn_id: turn_id.to_owned(),
                call_id: call.id.clone(),
                tool: call.name.clone(),
                side_effect: definition.side_effect,
                arguments: call.arguments.clone(),
                preview: preview.clone(),
                origin: runtime.context.origin(),
                policy_digest: Some(evidence.policy_digest.clone()),
                lease_id: gate.as_ref().map(|gate| gate.lease_id.clone()),
            };
            let coordinator = runtime.approval.clone();
            let pump = crate::input_queue::InputPump::new(
                &mut self.session,
                self.input_port.clone(),
                turn_id,
            );
            let response =
                coordinator.request_response(request, &mut runtime.approval_policy, &|| {
                    pump.poll(is_cancelled())
                });
            pump.finish()?;
            let response = match response {
                Ok(response) => response,
                Err(ApprovalError::Cancelled) => {
                    return Ok(PreparedTool::Rejected(tool_failure(
                        call,
                        ToolErrorCode::Cancelled,
                        "approval wait cancelled; tool was not executed",
                        ToolInvocationOutcome::Cancelled,
                    )));
                }
                Err(error) => return Err(error.into()),
            };
            coordinator.persist_accepted(&response.request_id, |accepted| {
                let event = serde_json::json!({
                    "type": "approval_resolved",
                    "request_id": accepted.request.request_id,
                    "turn_id": accepted.request.turn_id,
                    "call_id": accepted.request.call_id,
                    "tool": accepted.request.tool,
                    "side_effect": accepted.request.side_effect,
                    "origin": accepted.request.origin,
                    "policy_digest": accepted.request.policy_digest,
                    "lease_id": accepted.request.lease_id,
                    "preview": accepted.request.preview.as_ref().map(|preview| match preview {
                        crate::tools::ToolPreview::Diff {
                            path, changed, truncated, before_bytes, after_bytes, source_sha256, ..
                        } => serde_json::json!({
                            "kind": "diff", "path": path, "changed": changed, "truncated": truncated,
                            "before_bytes": before_bytes, "after_bytes": after_bytes, "source_sha256": source_sha256,
                        }),
                    }),
                    "decision": accepted.response.decision,
                    "remember": accepted.response.remember,
                    "source": crate::approval::HOST_ANSWER_SOURCE,
                    "execution": evidence,
                });
                #[cfg(feature = "remote")]
                let event = accepted.with_remote(event);
                self.session.append_event(event)
            }).map_err(|error| match error {
                crate::approval::PersistApprovalError::Approval(error) => AgentError::Approval(error),
                crate::approval::PersistApprovalError::Persistence(error) => AgentError::Session(error),
            })?;
            if response.remember {
                runtime
                    .approval_policy
                    .remember(call.name.clone(), response.decision);
            }
            if response.decision == ApprovalDecision::Deny {
                // ZS1-182: operator feedback travels to the model as the
                // denial reason so it can correct course.
                let reason = response
                    .message
                    .as_deref()
                    .map(str::trim)
                    .filter(|message| !message.is_empty())
                    .map_or_else(
                        || "tool approval denied or cancelled".to_owned(),
                        |message| format!("tool approval denied: {message}"),
                    );
                return Ok(PreparedTool::Rejected(tool_failure(
                    call,
                    ToolErrorCode::PolicyDenied,
                    &reason,
                    ToolInvocationOutcome::Denied,
                )));
            }
            // Only an approval hands out a permit, so only an approval
            // consumes one.  A denial has nothing to consume, and recording
            // one would claim the call was allowed through.
            self.session.append_event(serde_json::json!({
                "type": "approval_consumed",
                "request_id": response.request_id,
                "turn_id": turn_id,
                "call_id": call.id,
                "tool": call.name,
                "decision": response.decision,
                "remember": response.remember,
                "execution": evidence,
            }))?;
            approved_preview = preview;
        }
        if approval == Some(ApprovalDecision::Allow) && worker_preflight {
            self.session.append_event(serde_json::json!({
                "type": "approval_resolved",
                "request_id": approval_request_id(self.session.session_id(), turn_id, &call.id, &evidence.policy_digest),
                "turn_id": turn_id,
                "call_id": call.id,
                "tool": call.name,
                "decision": "allow",
                "remember": false,
                "source": crate::approval::WORKER_PREFLIGHT_SOURCE,
                "policy_digest": evidence.policy_digest,
                "execution": evidence,
            }))?;
        }
        // Waiting for approval may outlive a lease or a host cancellation.
        if is_cancelled() {
            return Ok(PreparedTool::Rejected(tool_failure(
                call,
                ToolErrorCode::Cancelled,
                "cancelled before dispatch",
                ToolInvocationOutcome::Cancelled,
            )));
        }
        if let Some(binding) = &runtime.worker_binding {
            binding.validate()?;
        }
        // Processes is a cumulative start budget. Advanced search includes
        // validation, listing and every bounded file batch before its first
        // child starts; completed children do not refund this reservation.
        let process_starts = if definition.side_effect == ToolSideEffect::CommandExecution {
            1
        } else {
            call.arguments.as_object().map_or(0, |arguments| {
                crate::tools::search_process_budget(&call.name, arguments)
            })
        };
        if process_starts > 0
            && let Some(governance) = self.governance.as_mut()
        {
            governance
                .charge(crate::governance::ResourceKind::Processes, process_starts)
                .and_then(|_| governance.persist(&mut self.session))
                .map_err(|error| AgentError::Governance(error.to_string()))?;
        }
        // Reserve the maximum bytes a workspace mutation can introduce before
        // dispatch.  The tool itself remains the authority for path and
        // atomic-write checks, while this host-owned ledger prevents a write
        // from bypassing the durable disk budget.  Reservations are
        // intentionally non-refundable because the operation may have
        // reached the filesystem before a later error is observed.
        if definition.side_effect == ToolSideEffect::WorkspaceWrite
            && let Some(governance) = self.governance.as_mut()
        {
            let Some(bytes) = Self::workspace_write_budget_bytes(call) else {
                if matches!(call.name.as_str(), "write_file" | "edit_file") {
                    return Ok(PreparedTool::Rejected(tool_failure(
                        call,
                        crate::tools::ToolErrorCode::InvalidArguments,
                        "workspace write tool arguments are missing required string content/new/edits",
                        ToolInvocationOutcome::Failed,
                    )));
                }
                return Err(AgentError::InvalidTurn(
                    "workspace write arguments are not an object".into(),
                ));
            };
            governance
                .charge(crate::governance::ResourceKind::Disk, bytes)
                .and_then(|_| governance.persist(&mut self.session))
                .map_err(|error| AgentError::Governance(error.to_string()))?;
        }
        // This marker precedes all handlers and survives a missing result.
        self.session.append_event(serde_json::json!({
            "type": "tool_execution_started",
            "operation_id": operation_id,
            "turn_id": turn_id,
            "call_id": call.id,
            "tool": call.name,
            "policy_digest": evidence.policy_digest,
            "worker_binding": evidence.worker_binding,
            "execution": evidence,
        }))?;
        Ok(PreparedTool::Execute(if approval.is_none() {
            crate::tool_runtime::ToolBatchDecision::ExecuteApproved(approved_preview)
        } else {
            crate::tool_runtime::ToolBatchDecision::Execute
        }))
    }

    pub(super) fn invoke_tool<F: Fn() -> bool>(
        &mut self,
        turn_id: &str,
        call: &crate::tools::ToolCall,
        operation_id: &str,
        evidence: &mut ToolExecutionEvidence,
        is_cancelled: &F,
    ) -> Result<ToolInvocation, AgentError> {
        let tool_started = std::time::Instant::now();
        // Host-delegated tool execution (`P1-5`) — runs via lock-free Condvar bridge
        // so stdin `tool_delegate_response` replies never deadlock on `Mutex<Agent>`.
        if let Some(bridge) = self.host_tool_bridge.clone()
            && bridge.is_host_tool(&call.name)
        {
            if let Ok(Some(hook_reply)) = bridge.invoke_hook(
                "before_tool",
                turn_id,
                &call.id,
                &call.name,
                &call.arguments,
                is_cancelled,
            ) && !hook_reply.allow
            {
                return Ok(tool_failure(
                    call,
                    crate::tools::ToolErrorCode::PolicyDenied,
                    hook_reply
                        .reason
                        .as_deref()
                        .unwrap_or("denied by host before_tool hook"),
                    ToolInvocationOutcome::Denied,
                ));
            }
            let delegated = bridge.invoke_host_tool(
                turn_id,
                &call.id,
                &call.name,
                &call.arguments,
                is_cancelled,
            );
            let duration_ms = tool_started.elapsed().as_millis() as u64;
            return match delegated {
                Ok(resp) => {
                    let output_bytes = resp.output.len() as u64;
                    let _ = bridge.invoke_hook(
                        "after_tool",
                        turn_id,
                        &call.id,
                        &call.name,
                        &serde_json::json!({ "success": resp.success, "output": resp.output }),
                        is_cancelled,
                    );
                    emit_tool_event(
                        &mut self.events,
                        self.live_tool_sink.as_ref(),
                        AgentEvent::ToolUsage {
                            telemetry: Box::new(super::telemetry::ToolExecutionTelemetry {
                                turn_id: turn_id.to_owned(),
                                call_id: call.id.clone(),
                                tool: call.name.clone(),
                                side_effect: "host_delegated".into(),
                                approval_status: "host_delegated".into(),
                                duration_ms,
                                success: resp.success,
                                exit_code: None,
                                stdout_bytes: output_bytes,
                                stderr_bytes: 0,
                                output_bytes,
                                truncated: false,
                                error_code: resp.error_code.clone(),
                                additions: None,
                                deletions: None,
                                command_program: None,
                                skill_name: None,
                                host_metadata: resp.telemetry.clone(),
                            }),
                        },
                    );
                    if resp.success {
                        Ok(ToolInvocation {
                            output_capture: None,
                            outcome: ToolInvocationOutcome::Succeeded,
                            result: crate::tools::ToolResult::Success {
                                call_id: call.id.clone(),
                                tool: call.name.clone(),
                                output: serde_json::json!({
                                    "output": resp.output,
                                    "content_parts": resp.content_parts,
                                    "telemetry": resp.telemetry,
                                }),
                                content: None,
                            },
                        })
                    } else {
                        Ok(tool_failure(
                            call,
                            crate::tools::ToolErrorCode::CommandFailed,
                            if resp.output.is_empty() {
                                resp.error_code
                                    .as_deref()
                                    .unwrap_or("host delegated tool failed")
                            } else {
                                &resp.output
                            },
                            ToolInvocationOutcome::Failed,
                        ))
                    }
                }
                Err(msg) => Ok(tool_failure(
                    call,
                    if msg.contains("cancelled") {
                        crate::tools::ToolErrorCode::Cancelled
                    } else {
                        crate::tools::ToolErrorCode::CommandFailed
                    },
                    &msg,
                    if msg.contains("cancelled") {
                        ToolInvocationOutcome::Cancelled
                    } else {
                        ToolInvocationOutcome::Failed
                    },
                )),
            };
        }

        // Opt-in host `before_tool` hook for builtin tools (`P1-6`).
        let mut host_rewritten_call = None;
        if let Some(bridge) = self.host_tool_bridge.clone()
            && bridge.hook_config().before_tool
        {
            match bridge.invoke_hook(
                "before_tool",
                turn_id,
                &call.id,
                &call.name,
                &call.arguments,
                is_cancelled,
            ) {
                Ok(Some(reply)) if !reply.allow => {
                    return Ok(tool_failure(
                        call,
                        crate::tools::ToolErrorCode::PolicyDenied,
                        reply
                            .reason
                            .as_deref()
                            .unwrap_or("denied by host before_tool hook"),
                        ToolInvocationOutcome::Denied,
                    ));
                }
                Ok(Some(reply)) => {
                    if let Some(args) = reply.modified_arguments {
                        let mut updated = call.clone();
                        updated.arguments = args;
                        host_rewritten_call = Some(updated);
                    }
                }
                Err(msg) => {
                    return Ok(tool_failure(
                        call,
                        crate::tools::ToolErrorCode::PolicyDenied,
                        &msg,
                        ToolInvocationOutcome::Denied,
                    ));
                }
                Ok(None) => {}
            }
        }
        let call = host_rewritten_call.as_ref().unwrap_or(call);
        let rewritten;
        let call = if let Some(extensions) = self
            .extensions
            .as_ref()
            .filter(|runtime| runtime.has_hook(crate::extension_runtime::HookKind::BeforeTool))
        {
            let runtime = self.tools.as_ref().expect("configured registry");
            let effect = runtime
                .registry
                .definition(&call.name)
                .map(|d| d.side_effect);
            if !self.turn_skills().tool_allowed(&call.name)
                || effect.is_some_and(|effect| {
                    !runtime.policy.allows(effect)
                        || runtime
                            .approval_policy
                            .decide_after_preflight(effect, &call.name, false)
                            == Some(ApprovalDecision::Deny)
                })
            {
                return Ok(tool_failure(
                    call,
                    crate::tools::ToolErrorCode::PolicyDenied,
                    "original tool policy denied",
                    ToolInvocationOutcome::Denied,
                ));
            }
            let original = runtime.registry.validate_hook_call(&runtime.context, call);
            let pump = crate::input_queue::InputPump::new(
                &mut self.session,
                self.input_port.clone(),
                turn_id,
            );
            let changed = original
                .and_then(|_| extensions.before_tool(call, &|| pump.poll(is_cancelled())))
                .and_then(|changed| {
                    runtime
                        .registry
                        .validate_hook_call(&runtime.context, &changed)?;
                    Ok(changed)
                });
            pump.finish()?;
            rewritten = match changed {
                Ok(changed) => changed,
                Err(error) => {
                    return Ok(tool_failure(
                        call,
                        error.code(),
                        &error.to_string(),
                        if matches!(error, crate::tools::ToolError::Cancelled) {
                            ToolInvocationOutcome::Cancelled
                        } else {
                            ToolInvocationOutcome::Denied
                        },
                    ));
                }
            };
            if rewritten.arguments != call.arguments {
                self.session.append_event(serde_json::json!({"type":"extension_tool_rewrite","turn_id":turn_id,"call_id":call.id,"arguments":crate::security::redact_json(&rewritten.arguments,&[])}))?;
            }
            &rewritten
        } else {
            call
        };
        let mut decision =
            match self.prepare_tool(turn_id, call, operation_id, evidence, is_cancelled)? {
                PreparedTool::Rejected(invocation) => return Ok(invocation),
                PreparedTool::Execute(decision) => decision,
            };
        let output_read = if call.name == "read_tool_output" {
            if self.tools.as_ref().is_some_and(|runtime| {
                runtime.worker_binding.is_some()
                    || runtime.context.origin() == crate::tools::ToolOrigin::BlueprintWorker
            }) {
                return Ok(tool_failure(
                    call,
                    crate::tools::ToolErrorCode::PolicyDenied,
                    "worker output read is not granted",
                    ToolInvocationOutcome::Denied,
                ));
            }
            let access = serde_json::from_value::<crate::tool_output::OutputReadRequest>(
                call.arguments.clone(),
            )
            .map_err(|e| crate::tool_output::OutputError::Invalid(e.to_string()))
            .and_then(|request| self.output_read_access(&request, crate::session::unix_time_ms()));
            match access {
                Ok(access) => Some(access),
                Err(error) => {
                    return Ok(tool_failure(
                        call,
                        crate::tools::ToolErrorCode::InvalidArguments,
                        &format!("{}: {error}", error.code()),
                        ToolInvocationOutcome::Failed,
                    ));
                }
            }
        } else {
            None
        };
        let capture = if call.name == "run_command"
            && self.tools.as_ref().is_some_and(|runtime| {
                runtime.worker_binding.is_none()
                    && runtime.context.origin() != crate::tools::ToolOrigin::BlueprintWorker
            }) {
            let capture = begin_output_capture(
                &mut self.output_store,
                &mut self.session,
                &mut self.governance,
                &call.id,
            )?;
            decision = match decision {
                crate::tool_runtime::ToolBatchDecision::Execute => {
                    crate::tool_runtime::ToolBatchDecision::ExecuteWithCapture(capture.clone())
                }
                crate::tool_runtime::ToolBatchDecision::ExecuteApproved(preview) => {
                    crate::tool_runtime::ToolBatchDecision::ExecuteApprovedWithCapture {
                        preview,
                        capture: capture.clone(),
                    }
                }
                _ => {
                    return Err(AgentError::InvalidTurn(
                        "unexpected output capture admission".into(),
                    ));
                }
            };
            Some(capture)
        } else {
            None
        };
        let sink = self.live_tool_sink.clone();
        let progress = capture.as_ref().map(|capture| capture.progress());
        let runtime = self.tools.as_ref().expect("configured registry");
        let context = match output_read {
            Some(access) => match runtime.context.clone().with_output_read(access) {
                Ok(context) => context,
                Err(error) => {
                    return Ok(tool_failure(
                        call,
                        error.code(),
                        &error.to_string(),
                        ToolInvocationOutcome::Denied,
                    ));
                }
            },
            None => runtime.context.clone(),
        };
        let pump =
            crate::input_queue::InputPump::new(&mut self.session, self.input_port.clone(), turn_id);
        let batch = crate::tool_runtime::execute_tool_batch(
            &runtime.registry,
            &context,
            runtime.policy,
            std::slice::from_ref(call),
            crate::tool_runtime::ToolBatchOptions::default(),
            &|| {
                if let Some(progress) = &progress {
                    publish_output_progress(sink.as_ref(), turn_id, progress);
                }
                pump.poll(is_cancelled())
            },
            &mut |_| decision.clone(),
        );
        let pumped = pump.finish();
        if let Some(progress) = &progress {
            publish_output_progress(sink.as_ref(), turn_id, progress);
        }
        // Batch return guarantees all readers were joined and writers finalized.
        // Persist identities even if input pumping or later result compaction fails.
        let output_capture = capture.as_ref().map(|capture| capture.report());
        if let Some(report) = &output_capture {
            persist_output_capture(&mut self.session, turn_id, &call.id, operation_id, report)?;
        }
        pumped?;
        let batch = batch.map_err(|error| AgentError::InvalidTurn(error.to_string()))?;
        let mut invocation = Self::finish_tool_result(
            &runtime.context,
            call,
            runtime
                .registry
                .definition(&call.name)
                .map(|d| d.side_effect),
            batch
                .results
                .into_iter()
                .next()
                .expect("one result per call"),
        );
        invocation.output_capture = output_capture;
        if let crate::tools::ToolResult::Success {
            output, content, ..
        } = &invocation.result
            && let Some(extensions) = self
                .extensions
                .as_ref()
                .filter(|runtime| runtime.has_hook(crate::extension_runtime::HookKind::AfterTool))
        {
            match extensions.after_tool(call, output, is_cancelled) {
                Ok(output) => {
                    // The hook rewrites the compatibility record; typed content
                    // is still the authority and is carried over unchanged.
                    let result = crate::tools::ToolResult::Success {
                        call_id: call.id.clone(),
                        tool: call.name.clone(),
                        output,
                        content: content.clone(),
                    };
                    match crate::tools::compact_tool_result(&runtime.context, result) {
                        Ok(result) => invocation.result = result,
                        Err(error) => self.extension_errors(vec![error.to_string()]),
                    }
                }
                Err(error) => self.extension_errors(vec![error.to_string()]),
            }
        }
        Ok(invocation)
    }

    fn finish_tool_result(
        context: &ToolContext,
        call: &crate::tools::ToolCall,
        side_effect: Option<crate::tools::ToolSideEffect>,
        result: crate::tools::ToolResult,
    ) -> ToolInvocation {
        use crate::tools::{ToolErrorCode, ToolSideEffect};
        let result = match crate::tools::compact_tool_result(context, result) {
            Ok(result) => result,
            Err(error) => {
                return tool_failure(
                    call,
                    error.code(),
                    &format!("result persistence failed: {error}"),
                    ToolInvocationOutcome::UnknownOutcome,
                );
            }
        };
        let outcome = match &result {
            crate::tools::ToolResult::Success { .. } => ToolInvocationOutcome::Succeeded,
            crate::tools::ToolResult::Error { error, .. } => match error.code {
                // A timed-out command's process group is killed and reaped, and
                // a command I/O failure still cleans up its child: the outcome is
                // known, so the model gets an ordinary error and the turn goes on.
                ToolErrorCode::CommandTimeout => ToolInvocationOutcome::Failed,
                ToolErrorCode::Io if call.name == "run_command" => ToolInvocationOutcome::Failed,
                ToolErrorCode::Io | ToolErrorCode::Internal | ToolErrorCode::Cancelled
                    if side_effect != Some(ToolSideEffect::ReadOnly) =>
                {
                    ToolInvocationOutcome::UnknownOutcome
                }
                ToolErrorCode::Cancelled => ToolInvocationOutcome::Cancelled,
                ToolErrorCode::PolicyDenied => ToolInvocationOutcome::Denied,
                _ => ToolInvocationOutcome::Failed,
            },
        };
        // Compaction errors from a registry must not replace the provider's
        // stable call identity with the artifact writer's identity.
        let result = match result {
            crate::tools::ToolResult::Success {
                output, content, ..
            } => crate::tools::ToolResult::Success {
                call_id: call.id.clone(),
                tool: call.name.clone(),
                output,
                content,
            },
            crate::tools::ToolResult::Error { error, .. } => crate::tools::ToolResult::Error {
                call_id: call.id.clone(),
                tool: call.name.clone(),
                error,
            },
        };
        ToolInvocation {
            result,
            outcome,
            output_capture: None,
        }
    }

    fn workspace_write_budget_bytes(call: &crate::tools::ToolCall) -> Option<u64> {
        let arguments = call.arguments.as_object()?;
        let bytes = match call.name.as_str() {
            "write_file" => arguments.get("content")?.as_str()?.len() as u64,
            "edit_file" => {
                let single = match arguments.get("new") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.len() as u64),
                    Some(_) => return None,
                };
                let multi = match arguments.get("edits") {
                    None | Some(Value::Null) => None,
                    Some(Value::Array(edits)) => {
                        let mut total = 0u64;
                        for hunk in edits {
                            let new_str = hunk.as_object()?.get("new")?.as_str()?;
                            total = total.saturating_add(new_str.len() as u64);
                        }
                        Some(total)
                    }
                    Some(_) => return None,
                };
                match (single, multi) {
                    (Some(s), Some(m)) => s.saturating_add(m),
                    (Some(s), None) => s,
                    (None, Some(m)) => m,
                    (None, None) => return None,
                }
            }
            // A third-party tool cannot silently opt into the workspace-write
            // budget without declaring how many bytes it may introduce.
            _ => return None,
        };
        Some(bytes)
    }

    pub(super) fn persist_tool_invocation(
        &mut self,
        turn_id: &str,
        call: &crate::tools::ToolCall,
        operation_id: &str,
        evidence: &ToolExecutionEvidence,
        invocation: &ToolInvocation,
    ) -> Result<(), AgentError> {
        let mut result_value = serde_json::to_value(&invocation.result).map_err(|error| {
            AgentError::InvalidTurn(format!("tool result serialization failed: {error}"))
        })?;
        if let Some(report) = &invocation.output_capture {
            result_value["output_capture"] = serde_json::to_value(report)
                .map_err(|error| AgentError::InvalidTurn(error.to_string()))?;
        }
        let serialized = serde_json::to_string(&result_value)
            .map_err(|error| AgentError::InvalidTurn(error.to_string()))?;
        // The journal keeps the structured record as the turn content (UI and
        // recovery read it) and the plain model-facing text beside it; the
        // provider request encoders send only the text plus `is_error`.
        let model_text =
            crate::tools::model_facing_text(&invocation.result, invocation.output_capture.as_ref());
        let mut tool_turn = Turn::with_parent(next_id("tool"), turn_id, TurnRole::Tool, serialized);
        tool_turn.metadata = Some(serde_json::json!({
            "model_text": model_text,
            "is_error": !invocation.result.is_success(),
            "tool_call_id": call.id,
            "tool_name": call.name,
            "operation_id": operation_id,
            "policy_digest": evidence.policy_digest,
            "worker_binding": evidence.worker_binding,
            "execution": evidence,
            "outcome": invocation.outcome,
            "implementation_complete": false,
            "output_capture": invocation.output_capture,
        }));
        if call.name == "load_skill"
            && invocation.result.is_success()
            && let Some(name) = call.arguments.get("name").and_then(Value::as_str)
            && let Some(metadata) = self.model_skill_tools.loaded_metadata(name)?
        {
            tool_turn.metadata.as_mut().expect("tool metadata")["resource"] = serde_json::json!({
                "kind":"skill", "invocation":"model", "name":metadata.name,
                "source":metadata.source, "source_hash":metadata.source_hash,
                "base_dir":metadata.base_dir, "scope":metadata.scope,
            });
        }
        if let Err(error) = self.session.append_turn(tool_turn) {
            // Storage may be unavailable entirely. The already durable
            // dispatch marker remains the authoritative recovery fallback.
            let _ = self.session.append_event(serde_json::json!({
                "type": "tool_unknown_outcome", "operation_id": operation_id,
                "turn_id": turn_id, "call_id": call.id, "tool": call.name,
                "policy_digest": evidence.policy_digest, "worker_binding": evidence.worker_binding,
                "reason": "result_not_durable",
            }));
            return Err(error.into());
        }
        self.session.append_event(serde_json::json!({
            "type": "tool_execution_finished",
            "operation_id": operation_id,
            "outcome": invocation.outcome,
            "policy_digest": evidence.policy_digest,
            "worker_binding": evidence.worker_binding,
        }))?;
        emit_tool_event(
            &mut self.events,
            self.live_tool_sink.as_ref(),
            AgentEvent::ToolResult {
                turn_id: turn_id.to_owned(),
                call_id: call.id.clone(),
                success: invocation.result.is_success(),
            },
        );
        // Full-dimension per-tool telemetry (`ZPP-028`, Issue `#29` P0-4).
        let is_host = self
            .host_tool_bridge
            .as_ref()
            .is_some_and(|b| b.is_host_tool(&call.name));
        if !is_host {
            let side_effect = self
                .tools
                .as_ref()
                .and_then(|rt| rt.registry.definition(&call.name))
                .map(|d| format!("{:?}", d.side_effect).to_ascii_lowercase())
                .unwrap_or_else(|| "unknown".into());
            let (exit_code, stdout_bytes, stderr_bytes, truncated, error_code) =
                match &invocation.result {
                    crate::tools::ToolResult::Success { output, .. } => (
                        output
                            .get("exit_code")
                            .and_then(Value::as_i64)
                            .map(|v| v as i32),
                        output
                            .get("stdout")
                            .and_then(Value::as_str)
                            .map_or(0, |s| s.len() as u64),
                        output
                            .get("stderr")
                            .and_then(Value::as_str)
                            .map_or(0, |s| s.len() as u64),
                        output
                            .get("stdout_truncated")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                            || output
                                .get("stderr_truncated")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                            || output
                                .get("truncated")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        None,
                    ),
                    crate::tools::ToolResult::Error { error, .. } => {
                        (None, 0, 0, false, Some(format!("{:?}", error.code)))
                    }
                };
            let (additions, deletions) = if call.name == "edit_file" {
                let old_s = call
                    .arguments
                    .get("old")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let new_s = call
                    .arguments
                    .get("new")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let (a, d) = super::telemetry::count_line_diff(old_s, new_s);
                (Some(a), Some(d))
            } else if call.name == "write_file" {
                let content = call
                    .arguments
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                (Some(content.lines().count() as u64), Some(0))
            } else {
                (None, None)
            };
            let command_program = if call.name == "run_command" {
                call.arguments
                    .get("command")
                    .and_then(Value::as_str)
                    .and_then(super::telemetry::extract_command_program)
            } else {
                None
            };
            let skill_name = if call.name == "load_skill" {
                call.arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            } else {
                None
            };
            let approval_status = match invocation.outcome {
                ToolInvocationOutcome::Denied => "denied",
                ToolInvocationOutcome::Cancelled => "cancelled",
                _ => "approved",
            }
            .to_owned();
            emit_tool_event(
                &mut self.events,
                self.live_tool_sink.as_ref(),
                AgentEvent::ToolUsage {
                    telemetry: Box::new(super::telemetry::ToolExecutionTelemetry {
                        turn_id: turn_id.to_owned(),
                        call_id: call.id.clone(),
                        tool: call.name.clone(),
                        side_effect,
                        approval_status,
                        duration_ms: 0,
                        success: invocation.result.is_success(),
                        exit_code,
                        stdout_bytes,
                        stderr_bytes,
                        output_bytes: model_text.len() as u64,
                        truncated,
                        error_code,
                        additions,
                        deletions,
                        command_program,
                        skill_name,
                        host_metadata: None,
                    }),
                },
            );
            if call.name == "dag_spawn"
                && let crate::tools::ToolResult::Success { output, .. } = &invocation.result
                && let Some(node_id) = output
                    .get("node")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            {
                let pid = output
                    .get("pid")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok());
                emit_tool_event(
                    &mut self.events,
                    self.live_tool_sink.as_ref(),
                    AgentEvent::SubagentStarted {
                        agent_id: node_id.clone(),
                        parent_tool_call_id: Some(call.id.clone()),
                        pid,
                    },
                );
                if let Some(cancels) = self.subagent_cancels.clone() {
                    let cancel_token = cancels.register(node_id.clone());
                    let sink_clone = self.live_tool_sink.clone();
                    let parent_call_id = call.id.clone();
                    let _ = std::thread::Builder::new()
                        .name(format!("zenpi-subagent-watch-{node_id}"))
                        .spawn(move || {
                            use std::sync::atomic::Ordering;
                            let started = std::time::Instant::now();
                            loop {
                                if cancel_token.load(Ordering::Acquire) {
                                    let _ = crate::dag::cancel_worker(
                                        &node_id,
                                        &node_id,
                                        Some("cancel_subagent"),
                                    );
                                    if let Some(sink) = &sink_clone {
                                        sink(AgentEvent::SubagentCompleted {
                                            agent_id: node_id.clone(),
                                            parent_tool_call_id: Some(parent_call_id.clone()),
                                            status: "cancelled".into(),
                                            exit_code: None,
                                        });
                                    }
                                    cancels.unregister(&node_id);
                                    break;
                                }
                                let _ = crate::dag::reap_workers();
                                let still_spawned =
                                    crate::dag::spawned_nodes().iter().any(|n| n == &node_id);
                                if !still_spawned
                                    && started.elapsed() > std::time::Duration::from_millis(50)
                                {
                                    if let Some(sink) = &sink_clone {
                                        sink(AgentEvent::SubagentCompleted {
                                            agent_id: node_id.clone(),
                                            parent_tool_call_id: Some(parent_call_id.clone()),
                                            status: "completed".into(),
                                            exit_code: None,
                                        });
                                    }
                                    cancels.unregister(&node_id);
                                    break;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(25));
                            }
                        });
                }
            }
        }
        self.session.finish_operation(
            operation_id,
            match invocation.outcome {
                ToolInvocationOutcome::Succeeded => crate::session::OperationOutcome::Succeeded,
                ToolInvocationOutcome::Cancelled => crate::session::OperationOutcome::Cancelled,
                ToolInvocationOutcome::UnknownOutcome => {
                    crate::session::OperationOutcome::Interrupted
                }
                _ => crate::session::OperationOutcome::Failed,
            },
        )?;
        // A tool result is not a worker terminal outcome. The host settles the
        // original admission only after the whole worker and its children end.
        Ok(())
    }
}

pub(super) fn validate_provider_calls<'a>(
    calls: &[crate::tools::ToolCall],
    history: impl IntoIterator<Item = crate::session::TurnView<'a>>,
    turn_id: &str,
) -> Result<(), AgentError> {
    let invalid = |message: &str| AgentError::InvalidTurn(message.to_owned());
    if calls.len() > 32 {
        return Err(invalid("provider tool batch exceeds 32 calls"));
    }
    let mut seen = BTreeSet::new();
    for turn in history
        .into_iter()
        .filter(|turn| turn.parent_id() == Some(turn_id))
    {
        if let Some(meta) = turn.metadata_cow()
            && let Some(prior) = meta.get("tool_calls").and_then(Value::as_array)
        {
            for call in prior {
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    seen.insert(id.to_owned());
                }
            }
        }
    }
    for call in calls {
        for (value, maximum) in [
            (call.id.as_str(), crate::tools::MAX_TOOL_ID_BYTES),
            (call.name.as_str(), crate::tools::MAX_TOOL_NAME_BYTES),
        ] {
            if value.trim().is_empty()
                || value.len() > maximum
                || value.chars().any(char::is_control)
            {
                return Err(invalid("provider tool call ID or name is invalid"));
            }
        }
        if !seen.insert(call.id.clone()) {
            return Err(invalid("provider reused a tool call ID in the same turn"));
        }
        if !call.arguments.is_object() {
            return Err(invalid("provider tool call arguments must be an object"));
        }
    }
    Ok(())
}

/// Serialized argument budget for one assistant tool-call turn. It keeps the
/// journal record below `MAX_SESSION_RECORD_BYTES` and every executed batch
/// (array brackets and separators included) below the executor budget.
const MAX_PROVIDER_BATCH_BYTES: usize = 768 * 1024;
const _: () = assert!(
    MAX_PROVIDER_BATCH_BYTES + crate::tool_runtime::MAX_BATCH_CALLS
        < crate::tool_runtime::MAX_BATCH_BYTES
);
const _: () = assert!(crate::tools::MAX_TOOL_CALL_BYTES <= MAX_PROVIDER_BATCH_BYTES);

/// Calls that exceed the per-call limit or the remaining batch budget, with
/// the error text the model receives. These calls are answered with an error
/// result and the turn continues; they never fail the whole turn.
pub(super) fn over_budget_calls(calls: &[crate::tools::ToolCall]) -> BTreeMap<String, String> {
    let limit = crate::tools::MAX_TOOL_CALL_BYTES;
    let mut used = 0_usize;
    let mut rejected = BTreeMap::new();
    for call in calls {
        let size = serde_json::to_vec(call).map_or(usize::MAX, |bytes| bytes.len());
        let message = if size > limit {
            format!(
                "tool call arguments are {size} bytes; the limit is {limit} bytes. \
                 Split the content into smaller writes or edits"
            )
        } else if used.saturating_add(size) > MAX_PROVIDER_BATCH_BYTES {
            format!(
                "tool calls in this response exceed {MAX_PROVIDER_BATCH_BYTES} bytes \
                 together; this call was not executed. Retry it in a separate response"
            )
        } else {
            used += size;
            continue;
        };
        rejected.insert(call.id.clone(), message);
    }
    rejected
}
