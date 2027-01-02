//! Lock-free-of-`Mutex<Agent>` Host Tool Delegation Bridge, Runtime Permission
//! State, Opt-In Host Tool Hooks, and Subagent Cancellation Registry (`ZPP-029`,
//! Issue `#29` P1-5, P1-6, P1-9).
//!
//! CRITICAL ARCHITECTURAL INVARIANT (`P0-TRAP-06`):
//! `HostToolBridge`, `RuntimePermissionState`, and `SubagentCancelRegistry` MUST
//! live in `Arc<...>` outside `Mutex<Agent>` (alongside `ApprovalCoordinator`) so
//! stdin frames (`tool_delegate_response`, `tool_hook_response`, `set_permission_mode`,
//! `cancel_subagent`) are processed immediately by `dispatch_host` even while an
//! active turn worker holds `Mutex<Agent>` blocked on a delegated host tool!
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::approval::ApprovalMode;
use crate::tools::{ToolDefinition, ToolSideEffect};

pub const DEFAULT_DELEGATE_TIMEOUT: Duration = Duration::from_secs(300);
pub const DEFAULT_HOOK_TIMEOUT: Duration = Duration::from_secs(30);

/// High-level runtime permission mode exposed by `set_permission_mode` (P1-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimePermissionMode {
    /// Read-only planning: side-effecting writes & commands are denied/gated.
    Plan,
    /// Standard build mode: prompts on side effects per approval policy.
    Build,
    /// Auto-allow file writes/edits while still prompting on shell commands.
    Edit,
    /// Auto-allow all workspace tool calls (sandbox/blueprint gates still apply).
    Yolo,
}

impl RuntimePermissionMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "plan" => Some(Self::Plan),
            "build" | "default" | "always" => Some(Self::Build),
            "edit" | "auto_edit" | "edit_auto_write" => Some(Self::Edit),
            "yolo" | "auto" | "never" => Some(Self::Yolo),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Build => "build",
            Self::Edit => "edit",
            Self::Yolo => "yolo",
        }
    }

    pub const fn to_approval_mode(self) -> ApprovalMode {
        match self {
            Self::Plan => ApprovalMode::Headless,
            Self::Build => ApprovalMode::Always,
            Self::Edit => ApprovalMode::ReadOnly,
            Self::Yolo => ApprovalMode::Never,
        }
    }

    /// True if `self` allows `side_effect` automatically without prompting.
    pub const fn auto_allows(self, side_effect: ToolSideEffect) -> bool {
        match self {
            Self::Plan => matches!(side_effect, ToolSideEffect::ReadOnly),
            Self::Build => false,
            Self::Edit => matches!(
                side_effect,
                ToolSideEffect::ReadOnly | ToolSideEffect::WorkspaceWrite
            ),
            Self::Yolo => true,
        }
    }

    /// True if `self` strictly forbids `side_effect` (e.g. writes/exec in `plan` mode).
    pub const fn denies(self, side_effect: ToolSideEffect) -> bool {
        matches!(self, Self::Plan) && !matches!(side_effect, ToolSideEffect::ReadOnly)
    }
}

/// Scope for `approve { remember_scope: "once" | "session" | "rule" }` (P1-6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RememberScope {
    #[default]
    Once,
    Session,
    Rule,
}

/// Shared runtime permission state held outside `Mutex<Agent>` so mid-turn
/// `set_permission_mode` takes effect immediately before the next tool dispatch.
#[derive(Debug)]
pub struct RuntimePermissionState {
    inner: Mutex<PermissionInner>,
}

#[derive(Debug)]
struct PermissionInner {
    mode: RuntimePermissionMode,
    session_allowed_tools: BTreeSet<String>,
    rule_allowed_patterns: BTreeSet<String>,
}

impl Default for RuntimePermissionState {
    fn default() -> Self {
        Self::new(RuntimePermissionMode::Build)
    }
}

impl RuntimePermissionState {
    pub fn new(mode: RuntimePermissionMode) -> Self {
        Self {
            inner: Mutex::new(PermissionInner {
                mode,
                session_allowed_tools: BTreeSet::new(),
                rule_allowed_patterns: BTreeSet::new(),
            }),
        }
    }

    pub fn mode(&self) -> RuntimePermissionMode {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).mode
    }

    pub fn set_mode(&self, mode: RuntimePermissionMode) -> RuntimePermissionMode {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let prev = g.mode;
        g.mode = mode;
        prev
    }

    pub fn record_grant(&self, tool: &str, scope: RememberScope) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match scope {
            RememberScope::Once => {}
            RememberScope::Session => {
                g.session_allowed_tools.insert(tool.to_owned());
            }
            RememberScope::Rule => {
                g.session_allowed_tools.insert(tool.to_owned());
                g.rule_allowed_patterns.insert(tool.to_owned());
            }
        }
    }

    pub fn is_granted(&self, tool: &str, side_effect: ToolSideEffect) -> bool {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.mode.denies(side_effect) {
            return false;
        }
        g.mode.auto_allows(side_effect)
            || g.session_allowed_tools.contains(tool)
            || g.rule_allowed_patterns.contains(tool)
    }

    pub fn is_denied(&self, side_effect: ToolSideEffect) -> bool {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.mode.denies(side_effect)
    }
}

/// Host-registered dynamic tool specification (P1-5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(default = "default_host_side_effect")]
    pub side_effect: ToolSideEffect,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

fn default_host_side_effect() -> ToolSideEffect {
    ToolSideEffect::CommandExecution
}

impl HostToolSpec {
    pub fn to_definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.clone(),
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
            side_effect: self.side_effect,
        }
    }
}

/// Optional multimodal content part returned by a host-delegated tool (P1-5 & P1-7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostToolContentPart {
    Text {
        text: String,
    },
    Image {
        mime_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base64: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blob_sha256: Option<String>,
    },
    File {
        mime_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base64: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blob_sha256: Option<String>,
    },
}

/// Host response to a `tool_delegate_request` frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostToolDelegateResponse {
    pub call_id: String,
    pub success: bool,
    #[serde(default)]
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content_parts: Vec<HostToolContentPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<Value>,
}

/// Opt-in host tool hook configuration (`before_tool` / `after_tool`, default off).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostHookConfig {
    #[serde(default)]
    pub before_tool: bool,
    #[serde(default)]
    pub after_tool: bool,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Host reply to a `tool_hook_request`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostHookResponse {
    pub hook_id: String,
    pub allow: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_arguments: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<Value>,
}

/// Builtin tool allow/deny filter configured by the host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltinToolFilter {
    #[serde(default)]
    pub allow: Option<BTreeSet<String>>,
    #[serde(default)]
    pub deny: BTreeSet<String>,
}

impl BuiltinToolFilter {
    pub fn permits(&self, name: &str) -> bool {
        if self.deny.contains(name) {
            return false;
        }
        match &self.allow {
            Some(allow) => allow.contains(name),
            None => true,
        }
    }
}

type PendingSlot<T> = Arc<(Mutex<Option<T>>, Condvar)>;

struct BridgeState {
    host_tools: BTreeMap<String, HostToolSpec>,
    builtin_filter: BuiltinToolFilter,
    hooks: HostHookConfig,
    pending_delegates: HashMap<String, PendingSlot<Result<HostToolDelegateResponse, String>>>,
    pending_hooks: HashMap<String, PendingSlot<Result<HostHookResponse, String>>>,
    outbound: Option<mpsc::Sender<Value>>,
    wake: Option<fn()>,
}

/// Parallel-safe host tool delegation & hook bridge living outside `Mutex<Agent>`.
pub struct HostToolBridge {
    next_hook_id: AtomicU64,
    state: Mutex<BridgeState>,
}

impl Default for HostToolBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for HostToolBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("HostToolBridge")
            .field("host_tools", &g.host_tools.len())
            .field("pending_delegates", &g.pending_delegates.len())
            .field("hooks", &g.hooks)
            .finish()
    }
}

impl HostToolBridge {
    pub fn new() -> Self {
        Self {
            next_hook_id: AtomicU64::new(1),
            state: Mutex::new(BridgeState {
                host_tools: BTreeMap::new(),
                builtin_filter: BuiltinToolFilter::default(),
                hooks: HostHookConfig::default(),
                pending_delegates: HashMap::new(),
                pending_hooks: HashMap::new(),
                outbound: None,
                wake: None,
            }),
        }
    }

    pub fn attach_outbound(&self, tx: mpsc::Sender<Value>) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .outbound = Some(tx);
    }

    pub fn attach_wake(&self, wake: fn()) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).wake = Some(wake);
    }

    fn notify_outbound_wake(&self) {
        let wake = self.state.lock().unwrap_or_else(|e| e.into_inner()).wake;
        if let Some(wake_fn) = wake {
            wake_fn();
        }
    }

    pub fn register_tools(
        &self,
        tools: Vec<HostToolSpec>,
        builtin_filter: Option<BuiltinToolFilter>,
        hooks: Option<HostHookConfig>,
    ) -> Result<Vec<String>, String> {
        let mut names = Vec::with_capacity(tools.len());
        for spec in &tools {
            if spec.name.trim().is_empty()
                || spec.name.len() > 128
                || !spec
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
            {
                return Err(format!("invalid host tool name `{}`", spec.name));
            }
            if !spec.input_schema.is_object() {
                return Err(format!(
                    "host tool `{}` input_schema must be a JSON object",
                    spec.name
                ));
            }
            names.push(spec.name.clone());
        }
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.host_tools.clear();
        for spec in tools {
            g.host_tools.insert(spec.name.clone(), spec);
        }
        if let Some(filter) = builtin_filter {
            g.builtin_filter = filter;
        }
        if let Some(hook_cfg) = hooks {
            g.hooks = hook_cfg;
        }
        Ok(names)
    }

    pub fn is_host_tool(&self, name: &str) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .host_tools
            .contains_key(name)
    }

    pub fn host_tool_definitions(&self) -> Vec<ToolDefinition> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .host_tools
            .values()
            .map(HostToolSpec::to_definition)
            .collect()
    }

    pub fn builtin_permitted(&self, name: &str) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .builtin_filter
            .permits(name)
    }

    pub fn hook_config(&self) -> HostHookConfig {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).hooks
    }

    /// Delegate a tool call to the host process, emitting `tool_delegate_request`
    /// and awaiting `tool_delegate_response` on a per-call `Condvar` (sibling
    /// parallel tools and stdin control frames are never blocked).
    pub fn invoke_host_tool(
        &self,
        turn_id: &str,
        call_id: &str,
        tool: &str,
        arguments: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<HostToolDelegateResponse, String> {
        let slot: PendingSlot<Result<HostToolDelegateResponse, String>> =
            Arc::new((Mutex::new(None), Condvar::new()));
        let (timeout, outbound) = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let spec = g
                .host_tools
                .get(tool)
                .ok_or_else(|| format!("host tool `{tool}` is not registered"))?;
            let timeout = spec
                .timeout_ms
                .map(Duration::from_millis)
                .unwrap_or(DEFAULT_DELEGATE_TIMEOUT);
            let outbound = g
                .outbound
                .clone()
                .ok_or_else(|| "host tool bridge outbound channel is not attached".to_owned())?;
            g.pending_delegates
                .insert(call_id.to_owned(), Arc::clone(&slot));
            (timeout, outbound)
        };

        let request_event = json!({
            "type": "tool_delegate_request",
            "turn_id": turn_id,
            "call_id": call_id,
            "tool": tool,
            "arguments": arguments,
        });
        if outbound.send(request_event).is_err() {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pending_delegates
                .remove(call_id);
            return Err("host tool bridge outbound channel closed".into());
        }
        self.notify_outbound_wake();

        let deadline = Instant::now() + timeout;
        let (lock, cv) = &*slot;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(result) = guard.take() {
                return result;
            }
            if cancelled() {
                drop(guard);
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pending_delegates
                    .remove(call_id);
                let _ = outbound.send(json!({
                    "type": "tool_delegate_cancel",
                    "turn_id": turn_id,
                    "call_id": call_id,
                    "tool": tool,
                    "reason": "cancelled",
                }));
                self.notify_outbound_wake();
                return Err("host tool delegation cancelled".into());
            }
            let now = Instant::now();
            if now >= deadline {
                drop(guard);
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pending_delegates
                    .remove(call_id);
                let _ = outbound.send(json!({
                    "type": "tool_delegate_cancel",
                    "turn_id": turn_id,
                    "call_id": call_id,
                    "tool": tool,
                    "reason": "timeout",
                }));
                self.notify_outbound_wake();
                return Err(format!(
                    "host tool `{tool}` timed out after {} ms",
                    timeout.as_millis()
                ));
            }
            let wait = (deadline - now).min(Duration::from_millis(20));
            let (next_guard, _) = cv
                .wait_timeout(guard, wait)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
        }
    }

    /// Resolve an in-flight delegated tool call from stdin (never touches `Mutex<Agent>`).
    pub fn resolve_delegate(&self, response: HostToolDelegateResponse) -> bool {
        let slot = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending_delegates
            .remove(&response.call_id);
        if let Some(slot) = slot {
            let (lock, cv) = &*slot;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(response));
            cv.notify_one();
            true
        } else {
            false
        }
    }

    /// Invoke an opt-in `before_tool` or `after_tool` host hook (P1-6).
    pub fn invoke_hook(
        &self,
        phase: &str,
        turn_id: &str,
        call_id: &str,
        tool: &str,
        payload: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<HostHookResponse>, String> {
        let (enabled, timeout, outbound) = {
            let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let enabled = match phase {
                "before_tool" => g.hooks.before_tool,
                "after_tool" => g.hooks.after_tool,
                _ => false,
            };
            let timeout = g
                .hooks
                .timeout_ms
                .map(Duration::from_millis)
                .unwrap_or(DEFAULT_HOOK_TIMEOUT);
            (enabled, timeout, g.outbound.clone())
        };
        if !enabled {
            return Ok(None);
        }
        let outbound = outbound
            .ok_or_else(|| "host hook enabled but outbound channel is not attached".to_owned())?;
        let hook_id = format!("hook-{}", self.next_hook_id.fetch_add(1, Ordering::Relaxed));
        let slot: PendingSlot<Result<HostHookResponse, String>> =
            Arc::new((Mutex::new(None), Condvar::new()));
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending_hooks
            .insert(hook_id.clone(), Arc::clone(&slot));

        if outbound
            .send(json!({
                "type": "tool_hook_request",
                "hook_id": hook_id,
                "phase": phase,
                "turn_id": turn_id,
                "call_id": call_id,
                "tool": tool,
                "payload": payload,
            }))
            .is_err()
        {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pending_hooks
                .remove(&hook_id);
            return Err("host hook channel closed".into());
        }
        self.notify_outbound_wake();

        let deadline = Instant::now() + timeout;
        let (lock, cv) = &*slot;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(res) = guard.take() {
                return res.map(Some);
            }
            if cancelled() {
                drop(guard);
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pending_hooks
                    .remove(&hook_id);
                return Err("host tool hook cancelled".into());
            }
            let now = Instant::now();
            if now >= deadline {
                drop(guard);
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pending_hooks
                    .remove(&hook_id);
                return Err(format!("host hook `{phase}` timed out"));
            }
            let wait = (deadline - now).min(Duration::from_millis(20));
            let (next_guard, _) = cv
                .wait_timeout(guard, wait)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
        }
    }

    pub fn resolve_hook(&self, response: HostHookResponse) -> bool {
        let slot = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending_hooks
            .remove(&response.hook_id);
        if let Some(slot) = slot {
            let (lock, cv) = &*slot;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(response));
            cv.notify_one();
            true
        } else {
            false
        }
    }

    /// Cancel all pending delegated tool calls and hooks (called on shutdown/cancel).
    pub fn cancel_all(&self, reason: &str) {
        let (delegates, hooks, outbound) = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                std::mem::take(&mut g.pending_delegates),
                std::mem::take(&mut g.pending_hooks),
                g.outbound.clone(),
            )
        };
        for (call_id, slot) in delegates {
            if let Some(tx) = &outbound {
                let _ = tx.send(json!({
                    "type": "tool_delegate_cancel",
                    "call_id": call_id,
                    "reason": reason,
                }));
                self.notify_outbound_wake();
            }
            let (lock, cv) = &*slot;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(Err(reason.to_owned()));
            cv.notify_one();
        }
        for (_, slot) in hooks {
            let (lock, cv) = &*slot;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(Err(reason.to_owned()));
            cv.notify_one();
        }
    }
}

/// Lock-free-of-`Mutex<Agent>` cancellation registry for active subagents (P1-9).
#[derive(Debug, Default)]
pub struct SubagentCancelRegistry {
    tokens: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl SubagentCancelRegistry {
    pub fn register(&self, agent_id: impl Into<String>) -> Arc<AtomicBool> {
        let token = Arc::new(AtomicBool::new(false));
        self.tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(agent_id.into(), Arc::clone(&token));
        token
    }

    pub fn unregister(&self, agent_id: &str) {
        self.tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(agent_id);
    }

    pub fn cancel(&self, agent_id: &str) -> bool {
        if let Some(token) = self
            .tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
        {
            token.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    pub fn cancel_all(&self) {
        for token in self
            .tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            token.store(true, Ordering::Release);
        }
    }
}
