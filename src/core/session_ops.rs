//! Agent construction, session lifecycle, live ownership, tree/output controls, and recovery helpers.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde_json::Value;

use super::cli_auth::backend_from_effective;
use super::turn_loop::{next_id, unix_time_ms, validate_worker_gate_binding};
use super::{
    Agent, AgentError, AgentEvent, AgentPhase, LiveToolEventSink, ToolInvocation,
    ToolInvocationOutcome, Turn,
};
use crate::{
    approval::ApprovalPolicy,
    b3::{Handoff, HandoffRecord},
    backend::{Backend, BackendError, EchoBackend},
    error::ZenpiError,
    session::SessionStore,
    tools::{SideEffectPolicy, ToolContext, ToolError, ToolRegistry},
};

impl Agent {
    /// Keep the session owner and policy; change only this request's host-selected tool root.
    pub fn with_tool_workspace<R>(
        &mut self,
        root: &Path,
        run: impl FnOnce(&mut Self) -> R,
    ) -> Result<R, AgentError> {
        self.with_tool_workspace_cancelable(root, &|| false, run)
    }

    pub fn with_tool_workspace_cancelable<R>(
        &mut self,
        root: &Path,
        cancelled: &dyn Fn() -> bool,
        run: impl FnOnce(&mut Self) -> R,
    ) -> Result<R, AgentError> {
        if self.phase != AgentPhase::Idle
            || self.input_port.has_pending()
            || self.input_port.is_preparing()
        {
            return Err(AgentError::NotIdle);
        }
        if cancelled() {
            return Err(BackendError::Cancelled.into());
        }
        let old = self
            .tools
            .as_ref()
            .ok_or_else(|| {
                AgentError::InvalidTurn("execution workspace requires host tools".into())
            })?
            .context
            .clone();
        if old.workspace_root() == root {
            return Ok(run(self));
        }
        let next = old
            .for_workspace(root)
            .map_err(|error| AgentError::InvalidTurn(error.to_string()))?;
        // Prepare both generations before revoking the original. Restoration
        // cannot depend on another fallible initialize after a tool has run.
        let extension_scope = if let Some(runtime) = self
            .extensions
            .as_ref()
            .filter(|runtime| runtime.has_loaded_extensions())
        {
            let tools = self.tools.as_ref().expect("validated tools");
            if tools.worker_binding.is_some() {
                return Err(AgentError::InvalidTurn(
                    "worker cannot rebind extension authority".into(),
                ));
            }
            let selected = runtime
                .prepare_workspace(root, cancelled)
                .map_err(extension_agent_error)?;
            let restored = runtime
                .prepare_workspace(old.workspace_root(), cancelled)
                .map_err(extension_agent_error)?;
            let mut base = (*tools.registry).clone();
            base.remove_extension_tools(&runtime.tool_names());
            let mut selected_registry = base.clone();
            selected.register_tools(&mut selected_registry)?;
            restored.register_tools(&mut base)?;
            if cancelled() {
                return Err(BackendError::Cancelled.into());
            }
            self.session.append_event(serde_json::json!({
                "type":"extensions_workspace_selected",
                "workspace_root":root,
                "generation":selected.lease().identity().generation,
                "restore_generation":restored.lease().identity().generation,
            }))?;
            Some((
                (selected, std::sync::Arc::new(selected_registry)),
                (restored, std::sync::Arc::new(base)),
            ))
        } else {
            None
        };
        struct Restore<'a> {
            agent: &'a mut Agent,
            context: Option<ToolContext>,
            extensions: Option<(
                crate::extension_runtime::ExtensionRuntime,
                std::sync::Arc<ToolRegistry>,
            )>,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                if let (Some(runtime), Some(context)) =
                    (self.agent.tools.as_mut(), self.context.take())
                {
                    runtime.context = context;
                }
                if let Some(candidate) = self.extensions.take() {
                    // Closing the Agent inside the request must remain terminal.
                    if self.agent.phase != AgentPhase::Closed {
                        if let Err(error) = self.agent.session.append_event(serde_json::json!({
                            "type":"extensions_workspace_restored",
                            "generation":candidate.0.lease().identity().generation,
                        })) {
                            self.agent.extension_errors(vec![error.to_string()]);
                        }
                        self.agent
                            .publish_extensions(candidate, "request_workspace_restored");
                    }
                }
            }
        }
        self.tools.as_mut().expect("validated tools").context = next;
        let restore_extensions = extension_scope.map(|(selected, restored)| {
            self.publish_extensions(selected, "request_workspace");
            restored
        });
        let guard = Restore {
            agent: self,
            context: Some(old),
            extensions: restore_extensions,
        };
        Ok(run(guard.agent))
    }
    /// Install a request-scoped live tool consumer. Restoration also occurs on
    /// errors and unwinding, so a subsequent job cannot inherit an old mailbox.
    pub fn with_live_tool_events<R>(
        &mut self,
        sink: std::sync::Arc<dyn Fn(AgentEvent) + Send + Sync>,
        run: impl FnOnce(&mut Self) -> R,
    ) -> R {
        struct Restore<'a> {
            agent: &'a mut Agent,
            previous: Option<LiveToolEventSink>,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.agent.live_tool_sink = self.previous.take();
            }
        }
        let previous = self.live_tool_sink.replace(sink);
        let guard = Restore {
            agent: self,
            previous,
        };
        run(guard.agent)
    }

    pub(super) fn provider_request_scope(
        &self,
        operation_id: &str,
        purpose: crate::backend::RequestPurpose,
    ) -> Result<crate::backend::RequestScope, AgentError> {
        let route = self.backend.request_binding(self.model.as_deref())?;
        let gate = self
            .tools
            .as_ref()
            .map(|runtime| runtime.context.checked_policy_evidence())
            .transpose()
            .map_err(AgentError::Tool)?
            .flatten();
        let binding = self
            .tools
            .as_ref()
            .and_then(|runtime| runtime.worker_binding.as_ref());
        if let Some(gate) = gate.as_ref() {
            let binding = binding.ok_or_else(|| {
                AgentError::InvalidTurn(
                    "provider request requires the original worker binding".into(),
                )
            })?;
            validate_worker_gate_binding(binding, gate)?;
        }
        Ok(crate::backend::RequestScope {
            owner_id: self.request_owner_id.clone(),
            session_id: self.session.session_id().to_owned(),
            operation_id: operation_id.to_owned(),
            purpose,
            route_digest: route.route_digest,
            identity_scope: route.identity_scope,
            policy_digest: gate.as_ref().map(|gate| gate.policy_digest.clone()),
            lease_id: gate.map(|gate| gate.lease_id),
        })
    }

    pub(super) fn provider_request_deadline(
        &self,
        scope: &crate::backend::RequestScope,
    ) -> Option<std::time::Instant> {
        let mut remaining_ms = self.governance.as_ref().map(|ledger| {
            ledger
                .limits()
                .max_wall_ms
                .saturating_sub(ledger.usage().wall_ms)
        });
        if scope.lease_id.is_some() {
            let now_ms = unix_time_ms();
            if let Some(binding) = self
                .tools
                .as_ref()
                .and_then(|runtime| runtime.worker_binding.as_ref())
            {
                let lease_remaining = binding.expires_at_ms.saturating_sub(now_ms);
                remaining_ms =
                    Some(remaining_ms.map_or(lease_remaining, |value| value.min(lease_remaining)));
            }
            if let Some(admission) = self
                .worker_admission_operation
                .as_ref()
                .and_then(|id| self.worker_budget.as_ref()?.operations().get(id))
            {
                let wall_remaining = admission
                    .reservation
                    .resources
                    .wall_ms
                    .saturating_sub(now_ms.saturating_sub(admission.reserved_at_ms));
                remaining_ms =
                    Some(remaining_ms.map_or(wall_remaining, |value| value.min(wall_remaining)));
            }
        }
        remaining_ms.and_then(|millis| {
            std::time::Instant::now().checked_add(std::time::Duration::from_millis(millis))
        })
    }

    pub fn new(session: SessionStore, backend: Box<dyn Backend>) -> Self {
        let model = backend.model().map(str::to_owned);
        let recovered = session.interrupted_operations();
        let adaptive_context_window = session
            .events()
            .iter()
            .rev()
            .find(|ev| {
                ev["type"] == "adaptive_context_window" && ev["model"].as_str() == model.as_deref()
            })
            .and_then(|ev| ev["new_window"].as_u64())
            .filter(|w| (4_096..=16_777_216).contains(w));
        let mut agent = Self {
            request_owner_id: next_id("request-owner"),
            owner_label: "discussion".into(),
            output_store: crate::tool_output::SessionOutputStore::default(),
            input_port: crate::input_queue::InputPort::new(session.session_id()),
            project_overrides: crate::config::ConfigOverrides::default(),
            auto_approve: false,
            backend,
            session,
            phase: AgentPhase::Idle,
            active_turn_id: None,
            active_steerable: true,
            model,
            max_tool_iterations: 1000,
            last_error: None,
            last_request_fingerprint: None,
            pending_request_metadata: None,
            events: Vec::new(),
            live_tool_sink: None,
            tools: None,
            context_budget: crate::context::ContextBudget::default(),
            context_budget_explicit: false,
            adaptive_context_window,
            compaction: crate::config::CompactionSettings::default(),
            skills: crate::skills::SkillSet::default(),
            resource_loader: None,
            active_resources: None,
            active_resource_inputs: BTreeMap::new(),
            stale_resource_skills: BTreeSet::new(),
            model_skill_tools: crate::skills::ModelSkillTools::default(),
            extensions: None,
            active_attachments: Vec::new(),
            pending_attachments: Vec::new(),
            governance: None,
            worker_budget: None,
            worker_admission_operation: None,
            live_owners: crate::session::LiveSessionRegistry::default(),
            system_prompt_home: None,
            usage_ledger: crate::usage_ledger::UsageLedger::default(),
            host_overrides: super::host_config::HostRuntimeOverrides::default(),
            host_tool_bridge: None,
            runtime_permissions: None,
            bg_tasks: None,
            subagent_cancels: None,
            breakdown_cache: super::telemetry::IncrementalBreakdownCache::default(),
        };
        for operation in recovered {
            agent.events.push(AgentEvent::Error {
                message: format!(
                    "interrupted {:?} operation {} requires explicit retry",
                    operation.kind, operation.operation_id
                ),
            });
        }
        agent
    }

    pub fn set_usage_ledger(&mut self, ledger: crate::usage_ledger::UsageLedger) {
        self.usage_ledger = ledger;
    }

    pub fn usage_ledger_mut(&mut self) -> &mut crate::usage_ledger::UsageLedger {
        &mut self.usage_ledger
    }

    pub fn host_overrides(&self) -> &super::host_config::HostRuntimeOverrides {
        &self.host_overrides
    }

    pub fn attach_host_bridge(
        &mut self,
        bridge: std::sync::Arc<crate::headless::host_bridge::HostToolBridge>,
    ) {
        self.host_tool_bridge = Some(bridge);
    }

    pub fn attach_runtime_permissions(
        &mut self,
        perms: std::sync::Arc<crate::headless::host_bridge::RuntimePermissionState>,
    ) {
        self.runtime_permissions = Some(perms);
    }

    pub fn attach_bg_tasks(&mut self, bg: std::sync::Arc<super::bg_tasks::BgTaskManager>) {
        if let Some(runtime) = self.tools.as_mut() {
            runtime.context = runtime
                .context
                .clone()
                .with_bg_tasks(std::sync::Arc::clone(&bg));
        }
        self.bg_tasks = Some(bg);
    }

    pub fn attach_subagent_cancels(
        &mut self,
        cancels: std::sync::Arc<crate::headless::host_bridge::SubagentCancelRegistry>,
    ) {
        self.subagent_cancels = Some(cancels);
    }

    /// Apply a dynamic host-injected configuration (`configure` / `switch_model_config`)
    /// strictly in process memory with zero secrets persisted to disk/WAL (`ZPP-026`).
    pub fn apply_host_configure(
        &mut self,
        req: &super::host_config::HostConfigureRequest,
    ) -> Result<super::host_config::HostConfigureReceipt, AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        let (network, attachment_roots) = req
            .validate_and_extract()
            .map_err(AgentError::InvalidTurn)?;
        let backend_rebuilt = req.base_url.is_some()
            || req.auth.is_some()
            || req.wire_api.is_some()
            || req.http_proxy.is_some()
            || req.ca_cert_path.is_some()
            || !req.custom_headers.is_empty();
        let (provider_id, model_id, wire_api_str, base_url_str) = if backend_rebuilt {
            let built =
                crate::backend::OpenAiCompatibleBackend::from_host_configure(req, &network)?;
            let model_name = built.model().to_owned();
            let wire_name = format!("{:?}", built.wire_api()).to_ascii_lowercase();
            let endpoint_str = built.endpoint().to_owned();
            self.backend = Box::new(built);
            self.model = Some(model_name.clone());
            (
                req.provider_id.clone().unwrap_or_else(|| "openai".into()),
                model_name,
                wire_name,
                endpoint_str,
            )
        } else {
            if let Some(model) = req
                .model_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.model = Some(model.to_owned());
            }
            (
                req.provider_id
                    .clone()
                    .unwrap_or_else(|| self.backend.name().to_owned()),
                self.model.clone().unwrap_or_default(),
                req.wire_api.clone().unwrap_or_else(|| "current".into()),
                req.base_url.clone().unwrap_or_default(),
            )
        };
        if let Some(window) = req.context_window {
            let reserved = req
                .max_output_tokens
                .unwrap_or(self.context_budget.reserved_output_tokens)
                .min(window.saturating_sub(1).max(1));
            self.set_context_budget(crate::context::ContextBudget {
                max_tokens: window,
                reserved_output_tokens: reserved,
            });
        }
        self.host_overrides.provider_id = Some(provider_id.clone());
        if let Some(level) = &req.reasoning_level {
            self.host_overrides.reasoning_level = Some(level.clone());
        }
        if let Some(override_prompt) = &req.system_prompt_override {
            self.host_overrides.system_prompt_override = Some(override_prompt.clone());
        }
        if let Some(append_prompt) = &req.system_prompt_append {
            self.host_overrides.system_prompt_append = Some(append_prompt.clone());
        }
        if let Some(cache_key) = &req.prompt_cache_key {
            self.host_overrides.prompt_cache_key = Some(cache_key.clone());
        }
        if let Some(roots) = attachment_roots {
            self.host_overrides.attachment_roots = roots;
        }
        self.host_overrides.network = network.clone();
        self.host_overrides.last_configure = Some(req.clone());
        let system_prompt_mode = if self.host_overrides.system_prompt_override.is_some() {
            "override"
        } else if self.host_overrides.system_prompt_append.is_some() {
            "append"
        } else {
            "default"
        };
        Ok(super::host_config::HostConfigureReceipt {
            provider_id,
            model_id,
            wire_api: wire_api_str,
            base_url: base_url_str,
            auth_configured: req
                .auth
                .as_ref()
                .is_some_and(super::host_config::HostAuth::is_configured),
            custom_header_keys: network.custom_headers.keys().cloned().collect(),
            reasoning_level: self.host_overrides.reasoning_level.clone(),
            max_output_tokens: req.max_output_tokens,
            context_window: req.context_window,
            proxy_configured: network.http_proxy.is_some(),
            ca_cert_configured: network.ca_cert_pem.is_some(),
            system_prompt_mode: system_prompt_mode.into(),
            prompt_cache_key_set: self.host_overrides.prompt_cache_key.is_some(),
            attachment_roots_count: self.host_overrides.attachment_roots.len(),
            event_format: req.event_format.clone().unwrap_or_else(|| "full".into()),
        })
    }

    /// Hydrate existing host chat history (Zenwork compatibility `P0-3`).
    pub fn hydrate_history(
        &mut self,
        req: &super::history_hydrate::HydrateHistoryRequest,
    ) -> Result<super::history_hydrate::HydrateHistoryReceipt, AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        super::history_hydrate::hydrate_session_history(&mut self.session, req)
    }

    /// WORM-safe rewind / truncate_after / branch fork via `SessionTree` active leaf (`0` `ftruncate`).
    pub fn rewind_to_turn(
        &mut self,
        target_turn_id: &str,
    ) -> Result<super::history_hydrate::SessionBranchReceipt, AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        super::history_hydrate::rewind_session_to_turn(&mut self.session, target_turn_id)
    }

    /// Spawn a sibling `Agent` bound to `session` that inherits this agent's
    /// in-memory host configuration, tools, approval policy, and usage ledger
    /// (`ZPP-033`, multi-session router `register` & independent `fork`).
    pub fn spawn_sibling_agent(&self, session: SessionStore) -> Result<Agent, AgentError> {
        let backend: Box<dyn Backend> = if let Some(req) = &self.host_overrides.last_configure {
            let (network, _) = req
                .validate_and_extract()
                .map_err(AgentError::InvalidTurn)?;
            if req.base_url.is_some()
                || req.auth.is_some()
                || req.wire_api.is_some()
                || req.http_proxy.is_some()
                || req.ca_cert_path.is_some()
                || !req.custom_headers.is_empty()
            {
                Box::new(
                    crate::backend::OpenAiCompatibleBackend::from_host_configure(req, &network)?,
                )
            } else {
                self.backend
                    .clone_backend()
                    .unwrap_or_else(|| Box::new(crate::backend::UnconfiguredBackend))
            }
        } else {
            self.backend
                .clone_backend()
                .unwrap_or_else(|| Box::new(crate::backend::UnconfiguredBackend))
        };
        let mut sibling = Agent::new(session, backend);
        sibling.model = self.model.clone();
        sibling.context_budget = self.context_budget;
        sibling.context_budget_explicit = self.context_budget_explicit;
        sibling.compaction = self.compaction;
        sibling.usage_ledger = self.usage_ledger.clone();
        sibling.host_overrides = self.host_overrides.clone();
        sibling.max_tool_iterations = self.max_tool_iterations;
        if let Some(runtime) = &self.tools {
            let mut ctx = runtime.context.clone();
            ctx = ctx.with_session_binding(
                sibling.session.path().to_path_buf(),
                sibling.session.session_id().to_owned(),
            );
            sibling.set_tools((*runtime.registry).clone(), ctx, runtime.policy);
            let _ = sibling.set_approval_policy(runtime.configured_approval_policy.clone());
        }
        Ok(sibling)
    }

    /// Non-destructive independent session fork: copies the current journal to
    /// `destination`, rewinds ONLY the newly created session to `target_turn_id`,
    /// and leaves the source session's active leaf untouched (`ZPP-033`, P1-3).
    pub fn fork_independent_session(
        &self,
        target_turn_id: &str,
        destination: &std::path::Path,
    ) -> Result<(Agent, super::history_hydrate::IndependentForkReceipt), AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        if target_turn_id.trim().is_empty() {
            return Err(AgentError::InvalidTurn(
                "target turn_id must not be empty".into(),
            ));
        }
        let mut forked_store = self.session.fork_to(destination)?;
        let branch =
            super::history_hydrate::rewind_session_to_turn(&mut forked_store, target_turn_id)?;
        let receipt = super::history_hydrate::IndependentForkReceipt {
            session_id: branch.session_id,
            parent_session_id: self.session.session_id().to_owned(),
            destination: destination.display().to_string(),
            target_turn_id: branch.target_turn_id,
            active_leaf: branch.active_leaf,
            visible_turns: branch.visible_turns,
            worm_preserved: true,
            forked_independent: true,
        };
        let sibling = self.spawn_sibling_agent(forked_store)?;
        Ok((sibling, receipt))
    }

    /// Persist terminal interruption markers for operations left open by a
    /// previous process. This is separate from construction so embedders can
    /// inspect recovery state without mutating the journal.
    pub fn acknowledge_recovery(
        &mut self,
    ) -> Result<Vec<crate::session::InterruptedOperation>, AgentError> {
        let interrupted = self
            .session
            .mark_interrupted_operations()
            .map_err(AgentError::from)?;
        let repaired = self.repair_transcript_gaps()?;
        if repaired > 0 {
            self.events.push(AgentEvent::Warning {
                message: format!(
                    "repaired {repaired} interrupted tool call(s) with synthetic results; side effects unknown, /recovery inspect for details"
                ),
            });
        }
        Ok(interrupted)
    }

    /// Shared headless/TUI contract. Busy hosts submit bounded tickets; idle
    /// hosts execute directly. Receipt is returned only after journal append.
    pub fn input_port(&self) -> crate::input_queue::InputPort {
        self.input_port.clone()
    }

    pub fn input_queue_request(
        &mut self,
        request: crate::protocol::InputQueueRequest,
    ) -> Result<crate::input_queue::InputQueueReply, AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        let mut queue = crate::input_queue::InputQueue::recover(&self.session, Default::default())
            .map_err(|e| AgentError::Recovery(e.to_string()))?;
        queue
            .execute_request(&mut self.session, request)
            .map_err(|e| AgentError::InvalidTurn(e.to_string()))
    }

    pub(super) fn repair_input_projections(&mut self) -> Result<(), AgentError> {
        crate::input_queue::InputQueue::recover(&self.session, Default::default())
            .and_then(|queue| queue.repair_projections(&mut self.session))
            .map_err(|e| AgentError::Recovery(e.to_string()))
    }

    pub(super) fn input_boundary(
        &mut self,
        gate: &crate::runtime::InputBoundaryGate,
        would_stop: bool,
        cancelled: bool,
    ) -> Result<bool, AgentError> {
        let parent = self
            .active_turn_id
            .clone()
            .ok_or(AgentError::NoActiveTurn)?;
        self.input_port
            .service(&mut self.session, &parent, cancelled)
            .map_err(|e| AgentError::Recovery(e.to_string()))?;
        if cancelled {
            gate.cancel();
            return Err(BackendError::Cancelled.into());
        }
        let mut queue = crate::input_queue::InputQueue::recover(&self.session, Default::default())
            .map_err(|e| AgentError::Recovery(e.to_string()))?;
        let boundary = gate
            .boundary(would_stop)
            .map_err(|e| AgentError::Recovery(e.to_string()))?;
        let inputs = queue
            .apply_boundary(&mut self.session, &boundary)
            .map_err(|e| AgentError::Recovery(e.to_string()))?;
        queue
            .repair_projections(&mut self.session)
            .map_err(|e| AgentError::Recovery(e.to_string()))?;
        Ok(!inputs.is_empty())
    }

    pub fn with_echo(session: SessionStore) -> Self {
        Self::new(session, Box::new(EchoBackend))
    }

    /// Prepare an independent project runtime. All fallible config, skills,
    /// tools and journal checks happen before callers publish the replacement.
    /// The current runtime can continue executing while the host retains it.
    pub fn prepare_project(
        &self,
        session_path: impl AsRef<Path>,
        cwd: impl AsRef<Path>,
    ) -> Result<Self, ZenpiError> {
        Self::prepare_project_with_options(
            session_path.as_ref(),
            cwd.as_ref(),
            self.project_overrides.clone(),
            self.backend_name() == "echo",
        )
    }

    pub fn project_overrides(&self) -> crate::config::ConfigOverrides {
        self.project_overrides.clone()
    }

    /// True when this owner was prepared under `--auto` (ZS1-180).  Read this
    /// instead of inspecting the approval mode: a `Never` mode says the owner
    /// does not prompt, which is not the same statement.
    pub fn auto_approve(&self) -> bool {
        self.auto_approve
    }

    /// Apply `--auto` to an already constructed root owner (ZS1-180): switch
    /// the approval mode to `Never` (keeping per-tool rules, so configured
    /// denials still hold) and record the explicit choice that
    /// `ProjectOwnerPool` propagates to every arch and project owner.
    pub fn enable_auto_approve(&mut self) {
        let mut policy = self.configured_approval_policy().unwrap_or_default();
        policy.mode = crate::approval::ApprovalMode::Never;
        self.set_approval_policy(policy);
        self.auto_approve = true;
    }

    pub fn prepare_project_with_options(
        session_path: &Path,
        cwd: &Path,
        overrides: crate::config::ConfigOverrides,
        echo_fixture: bool,
    ) -> Result<Self, ZenpiError> {
        Self::prepare_project_with_approval(session_path, cwd, overrides, echo_fixture, false)
    }

    /// Prepare one project owner with an explicit auto-approval choice
    /// (ZS1-180). `auto_approve` selects `Never` instead of the default
    /// `ReadOnly` so `--auto` reaches every project and arch owner.
    pub fn prepare_project_with_approval(
        session_path: &Path,
        cwd: &Path,
        overrides: crate::config::ConfigOverrides,
        echo_fixture: bool,
        auto_approve: bool,
    ) -> Result<Self, ZenpiError> {
        let cwd = cwd.canonicalize()?;
        let context = ToolContext::new(&cwd).map_err(|e| ZenpiError::Message(e.to_string()))?;
        // Validate project configuration even for the explicit fixture backend.
        let effective = crate::config::resolve_workspace(&overrides, Some(&cwd))?;
        let backend: Box<dyn Backend> = if echo_fixture {
            Box::new(EchoBackend)
        } else {
            backend_from_effective(effective)?
        };
        let paths = crate::config::ConfigPaths::discover()?;
        let resource_paths = default_resource_paths(&paths, &cwd);
        let registry = ToolRegistry::with_default_builtins()
            .map_err(|e| ZenpiError::Message(e.to_string()))?;
        let session = SessionStore::open_in_workspace(session_path, &cwd)?;
        let mut agent = Self::new(session, backend);
        if overrides.model.is_none() {
            agent.restore_model_selection()?;
        }
        agent.project_overrides = overrides;
        agent.system_prompt_home = Some(paths.root.clone());
        agent.set_tools_with_resources(registry, context, SideEffectPolicy::all_builtins())?;
        agent.restore_resources(resource_paths, || false)?;
        agent.configure_extensions(&paths.extensions, || false)?;
        agent.set_approval_policy(ApprovalPolicy {
            mode: if auto_approve {
                crate::approval::ApprovalMode::Never
            } else {
                crate::approval::ApprovalMode::ReadOnly
            },
            ..ApprovalPolicy::default()
        });
        agent.auto_approve = auto_approve;
        // Like the CLI start-up: close interrupted operations and answer
        // dangling tool calls, so a strict provider accepts the history.
        agent.acknowledge_recovery()?;
        Ok(agent)
    }

    pub fn backend_name(&self) -> &str {
        self.backend.name()
    }

    pub fn session(&self) -> &SessionStore {
        &self.session
    }

    pub fn session_mut(&mut self) -> &mut SessionStore {
        &mut self.session
    }

    /// Register this host as the live owner of its session. Registration is
    /// explicit and in-memory; it never starts a scheduler or provider turn.
    pub fn register_live_owner(
        &mut self,
        owner_epoch: u64,
        workspace: impl Into<String>,
        now_ms: u64,
    ) -> Result<(), AgentError> {
        self.live_owners.register(
            self.session.session_id().to_owned(),
            owner_epoch,
            workspace,
            now_ms,
        )?;
        Ok(())
    }

    pub fn heartbeat_live_owner(&mut self, owner_epoch: u64, now_ms: u64) -> bool {
        self.live_owners
            .heartbeat(self.session.session_id(), owner_epoch, now_ms)
    }

    pub fn unregister_live_owner(&mut self, owner_epoch: u64) -> bool {
        self.live_owners
            .unregister(self.session.session_id(), owner_epoch)
    }

    pub fn claim_live_mailbox(
        &mut self,
        workspace: &str,
        digest: Option<&str>,
        now_ms: u64,
        ttl_ms: u64,
    ) -> Result<Option<crate::session::MailboxMessage>, AgentError> {
        Ok(match digest {
            Some(digest) => Some(self.live_owners.claim_message(
                &self.session,
                workspace,
                digest,
                now_ms,
                ttl_ms,
            )?),
            None => self
                .live_owners
                .claim_next(&self.session, workspace, now_ms, ttl_ms)?,
        })
    }

    pub fn finish_live_mailbox(
        &mut self,
        workspace: &str,
        digest: &str,
        result: serde_json::Value,
        succeeded: bool,
        now_ms: u64,
        ttl_ms: u64,
    ) -> Result<crate::session::MailboxMessage, AgentError> {
        Ok(self.live_owners.finish_claim(
            &self.session,
            workspace,
            digest,
            result,
            succeeded,
            now_ms,
            ttl_ms,
        )?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_live_mailbox_with_reply(
        &mut self,
        sender: &SessionStore,
        workspace: &str,
        digest: &str,
        result: serde_json::Value,
        succeeded: bool,
        now_ms: u64,
        ttl_ms: u64,
    ) -> Result<
        (
            crate::session::MailboxMessage,
            crate::session::MailboxMessage,
        ),
        AgentError,
    > {
        Ok(self.live_owners.finish_claim_with_reply(
            &self.session,
            sender,
            workspace,
            digest,
            result,
            succeeded,
            now_ms,
            ttl_ms,
        )?)
    }

    /// Selected entry ancestry for display and model preparation. Physical
    /// history remains available through SessionStore for audit/replay cursors.
    pub fn selected_history(&self) -> Result<Vec<Turn>, AgentError> {
        Ok(self.session.selected_tree_turns(&|| false)?)
    }

    pub fn tree_request(
        &mut self,
        request: crate::protocol::TreeRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value, AgentError> {
        use crate::protocol::TreeAction as A;
        request
            .validate()
            .map_err(|e| AgentError::InvalidTurn(e.to_string()))?;
        if request.session_id != self.session.session_id() {
            return Err(AgentError::InvalidTurn(
                "tree selection belongs to a different session".into(),
            ));
        }
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if cancelled() {
            return Err(BackendError::Cancelled.into());
        }
        if let A::List { cursor, limit } = request.tree {
            return serde_json::to_value(
                self.session.tree_snapshot(cancelled)?.page(cursor, limit)?,
            )
            .map_err(|e| AgentError::InvalidTurn(e.to_string()));
        }
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        let queue = crate::input_queue::InputQueue::recover(&self.session, Default::default())
            .map_err(|e| AgentError::InvalidTurn(e.to_string()))?;
        // Unsettled operations stay journaled and fork validation already
        // refuses to inherit their results; navigation itself is the escape
        // hatch and is not fenced. Pending input and attachments still block.
        if queue.has_pending() || !self.pending_attachments.is_empty() {
            return Err(AgentError::InvalidTurn(
                "tree navigation requires no pending input or attachments".into(),
            ));
        }
        match request.tree {
            A::List { .. } => unreachable!(),
            A::Enable {} => {
                self.session.enable_tree(Default::default(), cancelled)?;
            }
            A::Annotate {
                entry_id,
                annotation,
            } => {
                self.session
                    .annotate_tree_entry(&entry_id, annotation, cancelled)?;
            }
            A::Select { leaf } => {
                let turns = self
                    .session
                    .tree_ancestry_turns(leaf.as_deref(), cancelled)?;
                crate::session_tree::validate_fork_turns(&turns)?;
                self.backend
                    .validate_history_model(&turns, self.model.as_deref())?;
                // All fallible context validation occurs before the durable leaf switch.
                self.session.semantic_checkpoint_at_tree_leaf(
                    leaf.as_deref(),
                    crate::context::ContextBudget {
                        max_tokens: u64::MAX,
                        reserved_output_tokens: 0,
                    },
                )?;
                self.session.select_tree_leaf(leaf.as_deref(), cancelled)?;
            }
            A::Fork { leaf, destination } => {
                let fork =
                    self.session
                        .fork_at_tree_leaf(leaf.as_deref(), destination, cancelled)?;
                return Ok(
                    serde_json::json!({"session_id":self.session.session_id(), "active_leaf":self.session.active_tree_leaf(), "fork": {"session_id":fork.session_id(), "path":fork.path()}, "tree":fork.tree_snapshot(&|| false)?.page(0, 32)?}),
                );
            }
        }
        serde_json::to_value(self.session.tree_snapshot(&|| false)?.page(0, 32)?)
            .map_err(|e| AgentError::InvalidTurn(e.to_string()))
    }

    pub fn tool_output_control(
        &mut self,
        request: crate::protocol::OutputRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value, crate::tool_output::OutputError> {
        use crate::tool_output::OutputError;
        request
            .validate()
            .map_err(|e| OutputError::Invalid(e.to_string()))?;
        if request.session_id != self.session.session_id() {
            return Err(OutputError::Invalid(
                "output request belongs to another session".into(),
            ));
        }
        if cancelled() {
            return Err(OutputError::Cancelled);
        }
        if let Some(read) = request.output.read_request() {
            return Ok(serde_json::to_value(
                self.read_tool_output(read, cancelled)?,
            )?);
        }
        match request.output {
            crate::protocol::OutputAction::Cleanup {
                call_id,
                confirm: true,
            } => Ok(
                serde_json::json!({"session_id":self.session.session_id().to_owned(),"call_id":call_id,"removed":self.cleanup_tool_output(call_id.as_deref())?}),
            ),
            _ => Err(OutputError::Invalid(
                "output cleanup requires explicit confirmation".into(),
            )),
        }
    }

    pub(super) fn output_read_access(
        &mut self,
        request: &crate::tool_output::OutputReadRequest,
        now_ms: u64,
    ) -> Result<crate::tool_output::OutputReadAccess, crate::tool_output::OutputError> {
        let reference = trusted_output_reference(&self.session, request, now_ms)?;
        let store = self
            .output_store
            .existing_store(self.session.path(), self.session.session_id())?;
        Ok(crate::tool_output::OutputReadAccess::new(store, reference))
    }
    pub fn read_tool_output(
        &mut self,
        request: crate::tool_output::OutputReadRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<crate::tool_output::OutputReadReply, crate::tool_output::OutputError> {
        if self.phase != AgentPhase::Idle {
            return Err(crate::tool_output::OutputError::Busy);
        }
        if cancelled() {
            return Err(crate::tool_output::OutputError::Cancelled);
        }
        let now = crate::session::unix_time_ms();
        self.output_read_access(&request, now)?
            .read(&request, now, cancelled)
    }
    /// Explicit host lifecycle action; ordinary close/resume retains unexpired output.
    pub fn cleanup_tool_output(
        &mut self,
        call_id: Option<&str>,
    ) -> Result<usize, crate::tool_output::OutputError> {
        self.cleanup_tool_output_with_receipt(call_id, |session, event| session.append_event(event))
    }

    pub(super) fn cleanup_tool_output_with_receipt(
        &mut self,
        call_id: Option<&str>,
        commit: impl FnOnce(&mut SessionStore, Value) -> Result<(), crate::session::SessionError>,
    ) -> Result<usize, crate::tool_output::OutputError> {
        use crate::tool_output::OutputError;
        if self.phase != AgentPhase::Idle || !self.operation_recovery().is_empty() {
            return Err(OutputError::Busy);
        }
        if let Some(call) = call_id
            && !self
                .session
                .events()
                .iter()
                .any(|event| event["type"] == "tool_output_captured" && event["call_id"] == call)
        {
            return Err(OutputError::Invalid(
                "call is not owned by this session".into(),
            ));
        }
        let now = crate::session::unix_time_ms();
        let session_id = self.session.session_id().to_owned();
        // One outstanding intent per session, reused on retries. Changing
        // scope cannot silently abandon an unresolved cleanup.
        let pending = pending_output_cleanup(&self.session).cloned();
        if pending
            .as_ref()
            .is_some_and(|event| event["call_id"].as_str() != call_id)
        {
            return Err(OutputError::Busy);
        }
        let store = match self
            .output_store
            .existing_store(self.session.path(), &session_id)
        {
            Ok(store) => Some(store),
            Err(OutputError::Missing) => None,
            Err(error) => return Err(error),
        };
        let plan: Vec<crate::tool_output::ArtifactRef> = if let Some(pending) = pending {
            let plan: Vec<crate::tool_output::ArtifactRef> =
                serde_json::from_value(pending["artifacts"].clone())?;
            if plan.len() > crate::tool_output::OutputLimits::default().max_files {
                return Err(OutputError::Quota);
            }
            plan
        } else {
            let plan = match &store {
                Some(store) => {
                    // Restrict the acknowledgement set to bounded current
                    // IDs, rather than retaining all historical receipts.
                    let current = store.retirement_ids()?;
                    let receipted = self
                        .session
                        .events()
                        .iter()
                        .filter(|event| {
                            event["type"] == "tool_output_cleanup"
                                && event["session_id"] == session_id
                        })
                        .filter_map(|event| event["artifact_ids"].as_array())
                        .flatten()
                        .filter_map(|id| id.as_str())
                        .filter(|id| current.contains(*id))
                        .map(str::to_owned)
                        .collect();
                    store.acknowledge_cleanup(&session_id, &receipted)?;
                    store.cleanup_plan(&session_id, call_id)?
                }
                None => Vec::new(),
            };
            // The intent pins full identities before any retirement or unlink.
            self.session.append_event(serde_json::json!({"type":"tool_output_cleanup_started","session_id":session_id,"call_id":call_id,"artifacts":plan,"at_ms":now}))
                .map_err(|error| OutputError::Invalid(format!("cleanup intent was not committed: {error}")))?;
            plan
        };
        let removed = match &store {
            Some(store) => store.cleanup_receipted(&session_id, call_id, &plan)?,
            None if plan.is_empty() => Vec::new(),
            None => return Err(OutputError::Interrupted),
        };
        let count = removed.len();
        commit(&mut self.session, serde_json::json!({"type":"tool_output_cleanup","session_id":session_id,"call_id":call_id,"removed":count,"artifact_ids":removed,"at_ms":now}))
            .map_err(|error| OutputError::Invalid(format!("cleanup pending durable receipt; retry or reopen to recover: {error}")))?;
        if let Some(store) = store {
            // The operation is committed. GC failure retains private recovery
            // metadata and quota charges; the next cleanup retries GC using
            // the durable receipt, without counting these IDs again.
            let _ = store.acknowledge_cleanup(&session_id, &removed.into_iter().collect());
        }
        Ok(count)
    }

    pub fn append_handoff(&mut self, handoff: Handoff) -> Result<(), AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        let handoff_id = handoff.handoff_id.clone();
        let to = handoff.to.clone();
        self.session.append_handoff(handoff)?;
        self.events.push(AgentEvent::Handoff { handoff_id, to });
        Ok(())
    }

    /// Append a signed handoff after validating it against the session
    /// boundary. The record remains opaque to the turn state machine.
    pub fn append_handoff_record(&mut self, handoff: HandoffRecord) -> Result<(), AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        handoff.validate_for(&handoff.to, self.session.session_id())?;
        let handoff_id = handoff.claim_id.clone();
        let to = Some(handoff.to.clone());
        self.session.append_handoff_record(handoff)?;
        self.events.push(AgentEvent::Handoff { handoff_id, to });
        Ok(())
    }

    /// A fresh conversation reuses this owner and its configured tool policy.
    /// All preparation is cancellable; the host checkpoint is the commit point.
    pub(crate) fn new_session_with_commit(
        &mut self,
        digest: &str,
        cancelled: &dyn Fn() -> bool,
        commit: impl FnOnce(
            &mut SessionStore,
            &crate::session::NewSessionFile,
        ) -> Result<(), AgentError>,
    ) -> Result<(), AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        let queue = crate::input_queue::InputQueue::recover(&self.session, Default::default())
            .map_err(|e| AgentError::InvalidTurn(e.to_string()))?;
        // Unsettled tool/operation outcomes stay durably recorded in the old
        // journal, and resuming that session still demands an explicit
        // retry/abandon decision. A fresh session neither retries nor
        // abandons them, so it must not be fenced by them; the transition
        // record keeps the old session path for later resolution. Pending
        // input and attachments are ephemeral user data and still block.
        if queue.has_pending() || !self.pending_attachments.is_empty() {
            let mut remedies: Vec<String> = queue
                .pending_received()
                .take(8)
                .map(|input| format!("{} (/input cancel {})", input.id, input.id))
                .collect();
            if !self.pending_attachments.is_empty() {
                remedies.push(format!(
                    "{} attachment(s) (send a turn to consume them first)",
                    self.pending_attachments.len()
                ));
            }
            return Err(AgentError::InvalidTurn(format!(
                "new session blocked by pending input or attachments: {}",
                remedies.join("; ")
            )));
        }
        if cancelled() {
            return Err(BackendError::Cancelled.into());
        }
        let old_path = self
            .session
            .path()
            .canonicalize()
            .map_err(crate::session::SessionError::from)?;
        let parent = old_path
            .parent()
            .ok_or_else(|| AgentError::InvalidTurn("session has no durable parent".into()))?;
        let (mut replacement, mut file) = SessionStore::create_fresh(
            parent,
            Path::new(&self.session.header().cwd),
            digest,
            cancelled,
        )?;
        let result = (|| {
            if let Some(descriptor) = self.backend.model_descriptor(self.model.as_deref())? {
                // A new session inherits the connection snapshot of the owner
                // that created it, so it does not silently follow a different
                // default profile later.
                let snapshot = Self::selection_snapshot_for(
                    self.backend.as_ref(),
                    &self.profile_hint(),
                    self.model.clone(),
                    self.backend.reasoning_effort().map(str::to_owned),
                    Some(&descriptor),
                )?;
                file.append_event(&mut replacement, snapshot.event())?;
            }
            self.replace_session_with_commit(replacement, cancelled, |replacement| {
                file.verify()?;
                commit(replacement, &file)?;
                file.retain();
                Ok(())
            })
        })();
        match result {
            Ok(()) => Ok(()),
            Err(error) => match file.cleanup() {
                Ok(()) => {
                    // A competing headless host may have appended its identical
                    // startup selection before winning the project checkpoint.
                    // Refresh that audit projection so this unchanged owner can
                    // accept the next turn with a current journal sequence.
                    self.session
                        .refresh_extension_audit_tail()
                        .map_err(|refresh| {
                            AgentError::InvalidTurn(format!("{error}; {refresh}"))
                        })?;
                    Err(error)
                }
                Err(cleanup) => Err(crate::session::SessionError::CandidateRetained(format!(
                    "{error}; {cleanup}"
                ))
                .into()),
            },
        }
    }

    /// Replace the session only while idle.  The old store is moved out only
    /// after the new path has recovered successfully.
    pub fn resume_session(&mut self, path: impl Into<PathBuf>) -> Result<(), AgentError> {
        self.resume_session_with_commit(path, |_| Ok(()))
    }

    /// Prepare a replacement completely, then commit host persistence before
    /// changing the live owner or revoking its input port. A rejected commit
    /// leaves the current session usable. No fallible work follows the hook.
    pub(crate) fn resume_session_with_commit(
        &mut self,
        path: impl Into<PathBuf>,
        commit: impl FnOnce(&SessionStore) -> Result<(), AgentError>,
    ) -> Result<(), AgentError> {
        self.resume_session_with_commit_cancelled(path, &|| false, commit)
    }

    pub(crate) fn resume_session_with_commit_cancelled(
        &mut self,
        path: impl Into<PathBuf>,
        cancelled: &dyn Fn() -> bool,
        commit: impl FnOnce(&SessionStore) -> Result<(), AgentError>,
    ) -> Result<(), AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase == AgentPhase::Running {
            return Err(AgentError::NotIdle);
        }
        let path = path.into();
        let inspected = SessionStore::open_existing(&path)?;
        // A resume preserves the durable project identity. Embedders may
        // configure a narrower ToolContext; do not reinterpret that explicit
        // tool scope as the session's workspace when comparing journals.
        let workspace = Path::new(&self.session.header().cwd);
        if Path::new(&inspected.header().cwd)
            .canonicalize()
            .map_err(crate::session::SessionError::from)?
            != workspace
                .canonicalize()
                .map_err(crate::session::SessionError::from)?
        {
            return Err(AgentError::InvalidTurn(
                "session belongs to another project; open that project first".into(),
            ));
        }
        drop(inspected);
        let replacement = SessionStore::open_existing_writable(path)?;
        self.replace_session_with_commit(replacement, cancelled, |replacement| commit(replacement))
    }

    fn replace_session_with_commit(
        &mut self,
        mut replacement: SessionStore,
        cancelled: &dyn Fn() -> bool,
        commit: impl FnOnce(&mut SessionStore) -> Result<(), AgentError>,
    ) -> Result<(), AgentError> {
        let replacement_governance = self
            .governance
            .as_ref()
            .map(|ledger| {
                crate::governance::BudgetLedger::restore(&replacement, ledger.limits())
                    .map_err(|error| AgentError::Governance(error.to_string()))
            })
            .transpose()?;
        let replacement_resources = self
            .resource_loader
            .as_ref()
            .map(|loader| restore_resource_state(&replacement, loader.paths().clone(), &cancelled))
            .transpose()?;
        let replacement_model = self.selected_model_for_session(&replacement)?;
        self.require_same_connection(&replacement_model.connection)?;
        // Ordered content is protocol authority, so a loaded journal is only
        // adopted while every recorded version, reference and media scope still
        // validates against this connection.
        self.validate_stored_turn_content(replacement.turns())?;
        let replacement_extensions = self
            .extensions
            .as_ref()
            .map(|runtime| {
                self.prepare_extensions(runtime.root(), replacement.session_id(), cancelled)
            })
            .transpose()?;
        if cancelled() {
            return Err(BackendError::Cancelled.into());
        }
        commit(&mut replacement)?;
        if replacement_model.drifted {
            Self::record_selection_adoption(
                self.backend.as_ref(),
                &mut replacement,
                replacement_model.model.clone(),
                replacement_model.effort.clone(),
            )?;
        }
        // A saved port belongs to one session owner. Revoke that handle before
        // replacing it so old clones can never acquire the new turn's scope.
        self.input_port.set_scope(None);
        self.input_port = crate::input_queue::InputPort::new(replacement.session_id());
        self.output_store = crate::tool_output::SessionOutputStore::default();
        self.session = replacement;
        if let Some(runtime) = self.tools.as_mut() {
            runtime.context.bind_session(
                self.session.path().to_path_buf(),
                self.session.session_id().to_owned(),
            );
            runtime
                .approval
                .bind_notification_session(self.session.session_id());
            runtime.approval_policy = runtime
                .configured_approval_policy
                .with_remembered_events(self.session.events());
        }
        self.model = replacement_model.model;
        self.backend
            .commit_reasoning_effort(replacement_model.effort);
        if let Some((loader, stale)) = replacement_resources {
            self.skills = loader.snapshot().skills.clone();
            self.resource_loader = Some(loader);
            self.stale_resource_skills = stale;
        }
        self.phase = AgentPhase::Idle;
        self.active_turn_id = None;
        self.input_port.set_scope(None);
        self.release_turn_staging_buffers();
        self.pending_attachments.clear();
        self.last_error = None;
        // Events belong to the session that produced them. Do not let
        // recovery or lifecycle notifications from the previous journal leak
        // into the first request on the replacement session.
        self.events.clear();
        self.governance = replacement_governance;
        let repaired = self.repair_transcript_gaps()?;
        if repaired > 0 {
            self.events.push(AgentEvent::Warning {
                message: format!(
                    "repaired {repaired} interrupted tool call(s) with synthetic results; side effects unknown, /recovery inspect for details"
                ),
            });
        }
        if let Some(candidate) = replacement_extensions {
            self.publish_extensions(candidate, "resume");
        }
        Ok(())
    }

    pub fn try_close(&mut self) -> Result<(), AgentError> {
        if self.phase == AgentPhase::Closed {
            return Ok(());
        }
        if let Some(runtime) = self.extensions.as_mut() {
            let errors = runtime.close("close");
            self.extension_errors(errors);
        }
        for (order, output) in self.skills.session_close_outputs().into_iter().enumerate() {
            self.session.append_event(serde_json::json!({
                "type": "skill_session_close",
                "order": order,
                "output": output,
            }))?;
        }
        self.output_store = crate::tool_output::SessionOutputStore::default();
        self.phase = AgentPhase::Closed;
        self.active_turn_id = None;
        self.input_port.set_scope(None);
        self.release_turn_staging_buffers();
        self.pending_attachments.clear();
        Ok(())
    }

    pub fn close(&mut self) {
        if let Err(error) = self.try_close() {
            self.last_error = Some(error.to_string());
            self.events.push(AgentEvent::Error {
                message: error.to_string(),
            });
            self.output_store = crate::tool_output::SessionOutputStore::default();
            self.phase = AgentPhase::Closed;
            self.active_turn_id = None;
            self.input_port.set_scope(None);
            self.release_turn_staging_buffers();
            self.pending_attachments.clear();
        }
    }

    /// Coalesce duplicate non-security metadata appends so unchanged metadata
    /// (for example repeated identical model/reasoning selection or unchanged
    /// resource provenance) avoids redundant WAL writes and `durable_sync`
    /// barriers, while every pre-side-effect, approval, and turn-finalization
    /// boundary remains strictly durable.
    pub(super) fn append_coalesced_metadata_event(
        &mut self,
        event: Value,
    ) -> Result<bool, AgentError> {
        if let Some(event_type) = event.get("type").and_then(Value::as_str)
            && self
                .session
                .events()
                .iter()
                .rev()
                .find(|existing| existing.get("type").and_then(Value::as_str) == Some(event_type))
                .is_some_and(|latest| latest == &event)
        {
            return Ok(false);
        }
        self.session.append_event(event)?;
        Ok(true)
    }
}

pub(super) fn display_option(value: Option<&str>) -> &str {
    value.unwrap_or("<not configured>")
}

pub(super) fn tool_failure(
    call: &crate::tools::ToolCall,
    code: crate::tools::ToolErrorCode,
    message: &str,
    outcome: ToolInvocationOutcome,
) -> ToolInvocation {
    let mut message = message.to_owned();
    if message.len() > 4096 {
        let mut boundary = 4096;
        while !message.is_char_boundary(boundary) {
            boundary -= 1;
        }
        message.truncate(boundary);
    }
    ToolInvocation {
        output_capture: None,
        result: crate::tools::ToolResult::Error {
            call_id: call.id.clone(),
            tool: call.name.clone(),
            error: crate::tools::ToolFailure { code, message },
        },
        outcome,
    }
}

fn pending_output_cleanup(session: &SessionStore) -> Option<&Value> {
    session
        .events()
        .iter()
        .rev()
        .find(|event| {
            event["session_id"] == session.session_id()
                && matches!(
                    event["type"].as_str(),
                    Some("tool_output_cleanup_started" | "tool_output_cleanup")
                )
        })
        .filter(|event| event["type"] == "tool_output_cleanup_started")
}

pub(super) fn begin_output_capture(
    output: &mut crate::tool_output::SessionOutputStore,
    session: &mut SessionStore,
    governance: &mut Option<crate::governance::BudgetLedger>,
    call_id: &str,
) -> Result<crate::tool_output::CommandOutputCapture, AgentError> {
    // Opening a capture runs expiry maintenance. Until cleanup recovery has
    // committed, it must not expire an intent's not-yet-retired identities.
    if pending_output_cleanup(session).is_some() {
        return Err(ToolError::InvalidCall(
            "output cleanup is pending; retry its original scope before capturing more output"
                .into(),
        )
        .into());
    }
    if let Some(ledger) = governance.as_mut() {
        ledger
            .charge(
                crate::governance::ResourceKind::Disk,
                crate::tool_output::command_disk_reservation(
                    crate::tool_output::OutputLimits::default(),
                ),
            )
            .and_then(|_| ledger.persist(session))
            .map_err(|error| AgentError::Governance(error.to_string()))?;
    }
    let now = crate::session::unix_time_ms();
    let store = output
        .store(session.path(), session.session_id(), now)
        .map_err(|error| ToolError::InvalidCall(format!("output capture: {error}")))?;
    crate::tool_output::CommandOutputCapture::new(store, session.session_id(), call_id, now)
        .map_err(|error| ToolError::InvalidCall(format!("output capture: {error}")).into())
}

pub(super) fn persist_output_capture(
    session: &mut SessionStore,
    turn_id: &str,
    call_id: &str,
    operation_id: &str,
    report: &crate::tool_output::CaptureReport,
) -> Result<(), AgentError> {
    session.append_event(serde_json::json!({
        "type": "tool_output_captured", "turn_id": turn_id, "call_id": call_id,
        "operation_id": operation_id, "output_capture": report,
    }))?;
    Ok(())
}

pub(super) fn tool_operation_id(turn_id: &str, call_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(turn_id.as_bytes());
    digest.update([0]);
    digest.update(call_id.as_bytes());
    format!("tool-{:x}", digest.finalize())
}

pub(super) fn resource_agent_error(error: crate::resource_loader::ResourceError) -> AgentError {
    if matches!(error, crate::resource_loader::ResourceError::Cancelled) {
        BackendError::Cancelled.into()
    } else {
        AgentError::InvalidTurn(error.to_string())
    }
}

pub fn default_resource_paths(
    paths: &crate::config::ConfigPaths,
    cwd: &Path,
) -> crate::resource_loader::ResourcePaths {
    crate::resource_loader::ResourcePaths {
        user_skills: paths.skills.clone(),
        project_skills: cwd.join(".zenpi/skills"),
        skill_paths: vec![],
        user_templates: paths.root.join("prompts"),
        project_templates: cwd.join(".zenpi/prompts"),
        template_paths: vec![],
        text_resources: vec![],
    }
}

pub(super) fn resource_selection_event(
    paths: &crate::resource_loader::ResourcePaths,
    snapshot: &crate::resource_loader::ResourceSnapshot,
) -> Value {
    let skill_hashes = snapshot
        .skills
        .metadata()
        .map(|metadata| (metadata.name.clone(), metadata.source_hash.clone()))
        .collect::<BTreeMap<_, _>>();
    serde_json::json!({"type": "resources_selected", "paths": paths, "generation": snapshot.generation, "skill_hashes": skill_hashes})
}

pub(super) fn restore_resource_state(
    session: &SessionStore,
    defaults: crate::resource_loader::ResourcePaths,
    cancelled: &impl Fn() -> bool,
) -> Result<(crate::resource_loader::ResourceLoader, BTreeSet<String>), AgentError> {
    let previous = session
        .events()
        .iter()
        .rev()
        .find(|event| event["type"] == "resources_selected")
        .cloned();
    let paths = match previous.as_ref() {
        Some(event) => serde_json::from_value(event["paths"].clone()).map_err(|error| {
            AgentError::InvalidTurn(format!("resource selection recovery: {error}"))
        })?,
        None => defaults,
    };
    let mut loader =
        crate::resource_loader::ResourceLoader::new(paths).map_err(resource_agent_error)?;
    let snapshot = loader.reload(cancelled).map_err(resource_agent_error)?;
    let mut expected = BTreeMap::<String, String>::new();
    let mut events_iter = session.events().iter();
    let mut turns_iter = session.iter_turn_views();
    for record in session.records() {
        match record.kind.as_str() {
            "event" => {
                if let Some(event) = events_iter.next()
                    && event["type"] == "resources_selected"
                {
                    expected =
                        serde_json::from_value(event["skill_hashes"].clone()).map_err(|error| {
                            AgentError::InvalidTurn(format!(
                                "invalid resource hash checkpoint: {error}"
                            ))
                        })?;
                }
            }
            "turn" => {
                if let Some(turn) = turns_iter.next()
                    && let Some(meta) = turn.metadata_cow()
                    && let Some(resource) = meta.get("resource")
                    && resource["kind"] == "skill"
                    && let (Some(name), Some(hash)) =
                        (resource["name"].as_str(), resource["source_hash"].as_str())
                {
                    expected.insert(name.to_owned(), hash.to_owned());
                }
            }
            _ => {}
        }
    }
    let stale = snapshot
        .skills
        .metadata()
        .filter(|metadata| {
            expected
                .get(&metadata.name)
                .is_some_and(|hash| hash != &metadata.source_hash)
        })
        .map(|metadata| metadata.name.clone())
        .collect();
    if cancelled() {
        return Err(BackendError::Cancelled.into());
    }
    Ok((loader, stale))
}

/// Resolve only host capture events preceded by their actual dispatch marker.
/// Copies of ArtifactRef in model/tool text, forked history, or request JSON are
/// deliberately not authority. The returned reference is bounded journal data.
fn trusted_output_reference(
    session: &crate::session::SessionStore,
    request: &crate::tool_output::OutputReadRequest,
    now_ms: u64,
) -> Result<crate::tool_output::ArtifactRef, crate::tool_output::OutputError> {
    use crate::tool_output::{ArtifactRef, OutputError, OutputLimits};
    request.validate()?;
    let mut found: Option<ArtifactRef> = None;
    for (sequence, event) in session.event_records() {
        if event["type"] != "tool_output_captured" {
            continue;
        }
        let Some(artifacts) = event["output_capture"]["artifacts"].as_array() else {
            continue;
        };
        for raw in artifacts
            .iter()
            .filter(|raw| raw["artifact_id"] == request.artifact_id)
        {
            let reference: ArtifactRef = serde_json::from_value(raw.clone())?;
            let operation = event["operation_id"]
                .as_str()
                .ok_or(OutputError::Integrity)?;
            let turn = event["turn_id"].as_str().ok_or(OutputError::Integrity)?;
            if event["call_id"] != request.call_id
                || reference.call_id != request.call_id
                || reference.session_id != session.session_id()
                || reference.version != 1
            {
                return Err(OutputError::Integrity);
            }
            let dispatched = session
                .event_records()
                .take_while(|(prior_seq, _)| *prior_seq < sequence)
                .any(|(_, prior_event)| {
                    prior_event["type"] == "tool_execution_started"
                        && prior_event["operation_id"] == operation
                        && prior_event["turn_id"] == turn
                        && prior_event["call_id"] == request.call_id
                        && matches!(
                            prior_event["tool"].as_str(),
                            Some("run_command" | "user_shell")
                        )
                });
            if !dispatched || found.as_ref().is_some_and(|old| old != &reference) {
                return Err(OutputError::Integrity);
            }
            found = Some(reference);
        }
    }
    let reference = found.ok_or_else(|| {
        OutputError::Invalid("artifact is not owned by this session and call".into())
    })?;
    if now_ms >= reference.expires_at_ms {
        return Err(OutputError::Expired);
    }
    if !reference.finalized {
        return Err(OutputError::Interrupted);
    }
    if reference.bytes_stored > reference.bytes_observed
        || reference.created_at_ms > reference.expires_at_ms
        || reference.expires_at_ms - reference.created_at_ms > 7 * 24 * 60 * 60 * 1000
        || reference.bytes_stored > OutputLimits::default().max_file_bytes
        || reference.sha256.as_deref().is_none_or(|sha| {
            sha.len() != 64
                || !sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        || (reference.complete
            && (reference.failure.is_some()
                || reference.truncated
                || reference.bytes_stored != reference.bytes_observed))
    {
        return Err(OutputError::Integrity);
    }
    if request.offset > reference.bytes_stored {
        return Err(OutputError::Invalid(
            "range starts after stored output".into(),
        ));
    }
    Ok(reference)
}

pub(super) fn extension_agent_error(error: crate::tools::ToolError) -> AgentError {
    if matches!(error, crate::tools::ToolError::Cancelled) {
        BackendError::Cancelled.into()
    } else {
        AgentError::Tool(error)
    }
}
