//! Read-only SSH fleet discovery (`~/.ssh/config` + `zenterm`-compatible host
//! inventory JSON profiles), per-host reconnect/health aggregation, and
//! `AgentGraphSnapshot` v1 publisher for remote hosts and headless workers.
//!
//! Inherits `#![forbid(unsafe_code)]` from `src/ssh/mod.rs`, never stores or
//! logs credentials/secrets, and never imports TUI modules.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::security::redact_text;
use crate::synergy::agent_graph::{
    AGENT_GRAPH_SCHEMA_VERSION, AgentEdgeDto, AgentEdgeKind, AgentGraphSnapshot, AgentKind,
    AgentNodeDto, AgentRuntimeMode, AgentStatus, INFRA_HOST_NODE_PREFIX, MAX_GRAPH_EDGES,
    MAX_GRAPH_NODES, PartitionOptions, PartitionedAgentGraph, filter_logical_agent_graph,
    partition_agent_graph_with_options,
};
use crate::synergy::{ConnectionPhase, HostKeyChallenge, RemoteHostSummary, RemoteSessionError};

use super::reconnect::{
    HostReconnectMachine, JitterSource, ReconnectAttemptOutcome, ReconnectCoordinator,
    ReconnectDialer, ReconnectPolicy, ReconnectTarget,
};
use super::transport::{
    RemoteHeadlessLaunch, RemoteSessionTarget, SshInvocationOptions, build_remote_headless_launch,
};
use super::{
    MAX_PATH_BYTES, ResolvedHost, SshConfig, SshConfigError, expand_tilde, load_ssh_config,
    ssh_word_safe, validate_host, validate_local_path, validate_proxy_jump, validate_user,
};

pub const MAX_FLEET_HOSTS: usize = 256;
pub const MAX_FLEET_WORKERS: usize = 512;
pub const MAX_INVENTORY_BYTES: usize = 1024 * 1024;
pub const MAX_LABEL_CHARS: usize = 128;
pub const MAX_TAG_CHARS: usize = 64;
pub const MAX_HOST_TAGS: usize = 16;
pub const MAX_ERROR_CHARS: usize = 256;
pub const DEFAULT_CONTROLLER_ID: &str = "local-controller";
/// Label prefix tagging infrastructural `ssh-host:* -> worker` edges.
pub const INFRA_HOST_EDGE_TAG: &str = "infra:host";

/// Errors produced during read-only fleet discovery or bounded registration.
#[derive(Debug, Error)]
pub enum FleetError {
    #[error("host inventory exceeds max size ({len} > {max} bytes)")]
    Oversize { len: usize, max: usize },
    #[error("invalid host profile: {0}")]
    InvalidProfile(String),
    #[error("ssh config error: {0}")]
    Config(#[from] SshConfigError),
    #[error("i/o error reading `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid host inventory JSON: {0}")]
    Json(String),
    #[error("fleet exceeded maximum host count ({0})")]
    HostLimit(usize),
    #[error("fleet exceeded maximum worker count ({0})")]
    WorkerLimit(usize),
}

/// Origin from which a [`HostProfile`] was discovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostSource {
    SshConfig,
    ZentermProfile,
    Manual,
}

/// Secret-free SSH host profile discovered from `~/.ssh/config` or a
/// `zenterm`-compatible host inventory JSON file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProfile {
    pub host_id: String,
    pub label: String,
    pub alias: String,
    pub hostname: String,
    pub port: u16,
    pub user: Option<String>,
    pub identity_files: Vec<PathBuf>,
    pub proxy_jump: Option<String>,
    pub default_cwd: Option<String>,
    pub tags: Vec<String>,
    pub source: HostSource,
    pub resolved: ResolvedHost,
}

impl HostProfile {
    /// Construct a host profile from a resolved `~/.ssh/config` alias.
    pub fn from_resolved(mut resolved: ResolvedHost, source: HostSource) -> Self {
        // Agent forwarding stays disabled regardless of profile/config input.
        resolved.forward_agent = false;
        Self {
            host_id: resolved.alias.clone(),
            label: resolved.alias.clone(),
            alias: resolved.alias.clone(),
            hostname: resolved.hostname.clone(),
            port: resolved.port,
            user: resolved.user.clone(),
            identity_files: resolved.identity_files.clone(),
            proxy_jump: resolved.proxy_jump.clone(),
            default_cwd: None,
            tags: Vec::new(),
            source,
            resolved,
        }
    }
}

/// Remote headless worker attached to a fleet host and optionally linked to a controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteWorkerNode {
    pub worker_id: String,
    pub host_id: String,
    pub label: String,
    /// Optional logical controller ID (`None` = independent worker, not grouped by SSH host).
    pub controller_id: Option<String>,
    pub edge_kind: AgentEdgeKind,
    pub cwd: String,
    pub worktree: String,
    pub status: AgentStatus,
    pub summary: String,
    pub heartbeat_ms: u64,
    pub session_ref: Option<String>,
    pub from_sequence: Option<u64>,
}

impl RemoteWorkerNode {
    /// Create a worker node linked to a logical controller via `AgentEdgeKind::Spawn`.
    pub fn spawned(
        worker_id: impl Into<String>,
        host_id: impl Into<String>,
        controller_id: impl Into<String>,
    ) -> Self {
        let worker_id = worker_id.into();
        let label = worker_id.clone();
        let controller = controller_id.into();
        Self {
            worker_id,
            host_id: host_id.into(),
            label,
            controller_id: (!controller.is_empty()).then_some(controller),
            edge_kind: AgentEdgeKind::Spawn,
            cwd: String::new(),
            worktree: "main".to_owned(),
            status: AgentStatus::Running,
            summary: String::new(),
            heartbeat_ms: 0,
            session_ref: None,
            from_sequence: None,
        }
    }

    /// Create an independent remote headless worker running on `host_id` with
    /// no logical parent/controller edge.
    pub fn independent(worker_id: impl Into<String>, host_id: impl Into<String>) -> Self {
        Self::spawned(worker_id, host_id, "")
    }

    /// Switch the controller link edge kind (e.g. `AgentEdgeKind::SharedGoal`).
    pub fn with_edge_kind(mut self, kind: AgentEdgeKind) -> Self {
        self.edge_kind = kind;
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = cwd.into();
        self
    }

    pub fn with_session_ref(mut self, session_ref: impl Into<String>) -> Self {
        self.session_ref = Some(session_ref.into());
        self
    }

    pub fn with_from_sequence(mut self, seq: u64) -> Self {
        self.from_sequence = Some(seq);
        self
    }
}

/// Aggregated per-host status combining discovery metadata, RTT, and reconnect state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetHostStatus {
    pub host_id: String,
    pub label: String,
    pub alias: String,
    pub hostname: String,
    pub port: u16,
    pub user: String,
    pub phase: ConnectionPhase,
    pub rtt_ms: Option<u64>,
    pub reconnect_attempt: u32,
    pub missed_probes: u32,
    pub active_sessions: u32,
    pub last_error: Option<String>,
    pub mitm_alert: bool,
    pub source: HostSource,
    pub default_cwd: Option<String>,
    pub tags: Vec<String>,
}

impl FleetHostStatus {
    /// Project onto transport-agnostic `crate::synergy::RemoteHostSummary`.
    pub fn to_remote_host_summary(&self) -> RemoteHostSummary {
        RemoteHostSummary {
            id: self.host_id.clone(),
            alias: if self.alias.is_empty() {
                self.label.clone()
            } else {
                self.alias.clone()
            },
            host: self.hostname.clone(),
            port: self.port,
            user: self.user.clone(),
            phase: if self.mitm_alert {
                ConnectionPhase::HostKeyPrompt
            } else {
                self.phase
            },
            latency_ms: self.rtt_ms,
            active_sessions: self.active_sessions,
            last_error: match (&self.last_error, self.mitm_alert) {
                (Some(err), _) => Some(redact_and_truncate(err, MAX_ERROR_CHARS)),
                (None, true) => Some("MITM alert: host key changed or revoked".to_owned()),
                (None, false) => None,
            },
        }
    }
}

#[derive(Debug, Clone)]
struct FleetHostEntry {
    profile: HostProfile,
    rtt_ms: Option<u64>,
    active_sessions: u32,
    last_error_override: Option<String>,
}

/// Multi-host SSH fleet aggregating discovery, per-host reconnect machines,
/// remote headless workers, dashboard summaries, and `AgentGraphSnapshot` output.
#[derive(Debug)]
pub struct RemoteFleet {
    ssh_config: SshConfig,
    hosts: BTreeMap<String, FleetHostEntry>,
    reconnect: ReconnectCoordinator,
    workers: BTreeMap<String, RemoteWorkerNode>,
    controller_id: String,
}

impl Default for RemoteFleet {
    fn default() -> Self {
        Self::new(SshConfig::default())
    }
}

impl RemoteFleet {
    pub fn new(ssh_config: SshConfig) -> Self {
        Self {
            ssh_config,
            hosts: BTreeMap::new(),
            reconnect: ReconnectCoordinator::new(),
            workers: BTreeMap::new(),
            controller_id: DEFAULT_CONTROLLER_ID.to_owned(),
        }
    }

    pub fn with_controller_id(mut self, controller_id: impl Into<String>) -> Self {
        let id = controller_id.into();
        if !id.is_empty() {
            self.controller_id = id;
        }
        self
    }

    /// Build a fleet read-only from an optional `~/.ssh/config` path and an
    /// optional `zenterm`-compatible host inventory JSON profile.
    pub fn from_discovery(
        ssh_config_path: Option<&Path>,
        profile_path: Option<&Path>,
        now_ms: u64,
    ) -> Result<Self, FleetError> {
        let (config, profiles) = discover_fleet_hosts(ssh_config_path, profile_path)?;
        let mut fleet = Self::new(config);
        for profile in profiles {
            fleet.register_profile(profile, now_ms)?;
        }
        Ok(fleet)
    }

    pub fn controller_id(&self) -> &str {
        &self.controller_id
    }

    pub fn host_count(&self) -> usize {
        self.hosts.len()
    }

    pub fn profile(&self, host_id: &str) -> Option<&HostProfile> {
        self.hosts.get(host_id).map(|entry| &entry.profile)
    }

    /// Register or refresh a single host profile and ensure its reconnect machine exists.
    pub fn register_profile(
        &mut self,
        mut profile: HostProfile,
        now_ms: u64,
    ) -> Result<(), FleetError> {
        validate_profile(&profile)?;
        profile.resolved.forward_agent = false;
        let host_id = profile.host_id.clone();
        if self.hosts.len() >= MAX_FLEET_HOSTS && !self.hosts.contains_key(&host_id) {
            return Err(FleetError::HostLimit(MAX_FLEET_HOSTS));
        }
        let policy = ReconnectPolicy::from_resolved_host(&profile.resolved);
        self.hosts
            .entry(host_id.clone())
            .and_modify(|entry| entry.profile = profile.clone())
            .or_insert(FleetHostEntry {
                profile,
                rtt_ms: None,
                active_sessions: 0,
                last_error_override: None,
            });
        if self.reconnect.host(&host_id).is_none() {
            self.reconnect.register_host(host_id, policy, now_ms);
        }
        Ok(())
    }

    /// Register all concrete non-wildcard aliases declared in `self.ssh_config`.
    pub fn register_ssh_config_hosts(&mut self, now_ms: u64) -> Result<usize, FleetError> {
        let aliases = self.ssh_config.aliases();
        for alias in &aliases {
            let profile =
                HostProfile::from_resolved(self.ssh_config.resolve(alias), HostSource::SshConfig);
            self.register_profile(profile, now_ms)?;
        }
        Ok(aliases.len())
    }

    /// Synchronize live `SshTransport::hosts()` summaries without clearing an active `MitmAlert`.
    pub fn sync_from_transport(&mut self, summaries: &[RemoteHostSummary], now_ms: u64) {
        let mut jitter = super::reconnect::ZeroJitter;
        for summary in summaries {
            let Some(entry) = self.hosts.get_mut(&summary.id) else {
                continue;
            };
            entry.rtt_ms = summary.latency_ms;
            entry.active_sessions = summary.active_sessions;
            entry.last_error_override = summary
                .last_error
                .as_deref()
                .map(|e| redact_and_truncate(e, MAX_ERROR_CHARS));
            let Some(m) = self.reconnect.host_mut(&summary.id) else {
                continue;
            };
            if m.state().is_halted_for_mitm() {
                continue;
            }
            let reason = |fb: &str| {
                entry
                    .last_error_override
                    .clone()
                    .unwrap_or_else(|| fb.to_owned())
            };
            match summary.phase {
                ConnectionPhase::Connected => {
                    let _ = m.on_connected(now_ms);
                }
                ConnectionPhase::Reconnecting { .. } => {
                    m.on_attempt_failed(now_ms, reason("reconnecting"), &mut jitter);
                }
                ConnectionPhase::Failed => {
                    m.on_disconnect(now_ms, reason("connection failed"));
                }
                ConnectionPhase::Disconnected => {
                    m.on_disconnect(now_ms, reason("disconnected"));
                }
                _ => {}
            }
        }
    }

    /// Record a successful connection for `host_id` and update RTT.
    pub fn record_connected(
        &mut self,
        host_id: &str,
        rtt_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<(), HostKeyChallenge> {
        let Some(machine) = self.reconnect.host_mut(host_id) else {
            return Ok(());
        };
        machine.on_connected(now_ms)?;
        if let Some(entry) = self.hosts.get_mut(host_id) {
            entry.rtt_ms = rtt_ms;
            entry.last_error_override = None;
        }
        Ok(())
    }

    /// Record a non-MITM connection failure with a redacted error summary.
    pub fn record_attempt_failed(
        &mut self,
        host_id: &str,
        reason: impl Into<String>,
        now_ms: u64,
        jitter: &mut dyn JitterSource,
    ) {
        let clean = redact_and_truncate(&reason.into(), MAX_ERROR_CHARS);
        if let Some(machine) = self.reconnect.host_mut(host_id) {
            machine.on_attempt_failed(now_ms, clean.clone(), jitter);
        }
        if let Some(entry) = self.hosts.get_mut(host_id) {
            entry.rtt_ms = None;
            entry.last_error_override = Some(clean);
        }
    }

    /// Transition `host_id` into fail-closed `MitmAlert`, halting auto-reconnect.
    pub fn record_mitm_alert(&mut self, host_id: &str, challenge: HostKeyChallenge) {
        if let Some(machine) = self.reconnect.host_mut(host_id) {
            machine.on_attempt_mitm(challenge);
        }
        if let Some(entry) = self.hosts.get_mut(host_id) {
            entry.rtt_ms = None;
        }
    }

    /// Step all due reconnect targets synchronously (deterministic test hook).
    pub fn step_reconnects(
        &mut self,
        targets: &[ReconnectTarget],
        now_ms: u64,
        jitter: &mut dyn JitterSource,
        dialer: &mut dyn ReconnectDialer,
    ) -> Vec<(String, ReconnectAttemptOutcome)> {
        let outcomes = self.reconnect.step_all_due(targets, now_ms, jitter, dialer);
        for (host_id, outcome) in &outcomes {
            if let Some(entry) = self.hosts.get_mut(host_id) {
                match outcome {
                    ReconnectAttemptOutcome::Connected { .. } => entry.last_error_override = None,
                    ReconnectAttemptOutcome::RetryScheduled { reason, .. } => {
                        entry.rtt_ms = None;
                        entry.last_error_override =
                            Some(redact_and_truncate(reason, MAX_ERROR_CHARS));
                    }
                    ReconnectAttemptOutcome::HaltedMitm { .. }
                    | ReconnectAttemptOutcome::HostKeyUnknown { .. }
                    | ReconnectAttemptOutcome::HaltedCancelled => entry.rtt_ms = None,
                    _ => {}
                }
            }
        }
        outcomes
    }

    /// Build fail-closed `known_hosts` reconnect targets for all fleet hosts.
    pub fn build_reconnect_targets(&self, default_known_hosts: &Path) -> Vec<ReconnectTarget> {
        self.hosts
            .values()
            .map(|e| {
                let p = &e.profile;
                ReconnectTarget::from_resolved_host(
                    &p.host_id,
                    &self.ssh_config,
                    &p.resolved,
                    default_known_hosts,
                )
                .unwrap_or_else(|_| {
                    let kh = p
                        .resolved
                        .user_known_hosts_file
                        .clone()
                        .unwrap_or_else(|| default_known_hosts.to_path_buf());
                    ReconnectTarget::new(p.host_id.clone(), p.hostname.clone(), p.port, kh)
                })
            })
            .collect()
    }

    /// Build a hardened remote headless launch command paired with its optional
    /// stdin LF-JSONL `{"type":"resume","from_sequence":N}\n` frame.
    pub fn build_remote_headless_launch(
        &self,
        host_id: &str,
        opts: &SshInvocationOptions,
        session: &RemoteSessionTarget,
        from_sequence: Option<u64>,
        remote_binary: &str,
    ) -> Result<RemoteHeadlessLaunch, RemoteSessionError> {
        let entry = self.hosts.get(host_id).ok_or_else(|| {
            RemoteSessionError::InvalidRequest(format!("unknown host `{host_id}`"))
        })?;
        let resolved = self
            .ssh_config
            .resolve_jump_chain(&entry.profile.resolved)
            .map_err(RemoteSessionError::InvalidRequest)?
            .pop()
            .ok_or_else(|| RemoteSessionError::InvalidRequest("empty hop chain".to_owned()))?;
        build_remote_headless_launch(&resolved, opts, session, from_sequence, remote_binary)
    }

    /// Register or update a remote headless worker node linked to its host and controller.
    pub fn upsert_worker(&mut self, worker: RemoteWorkerNode) -> Result<(), FleetError> {
        if worker.worker_id.is_empty() || worker.worker_id.chars().any(char::is_control) {
            return Err(FleetError::InvalidProfile(
                "worker_id must be non-empty and free of control characters".to_owned(),
            ));
        }
        if !self.hosts.contains_key(&worker.host_id) {
            return Err(FleetError::InvalidProfile(format!(
                "unknown fleet host `{}` for worker `{}`",
                worker.host_id, worker.worker_id
            )));
        }
        if self.workers.len() >= MAX_FLEET_WORKERS && !self.workers.contains_key(&worker.worker_id)
        {
            return Err(FleetError::WorkerLimit(MAX_FLEET_WORKERS));
        }
        let mut clean = worker;
        clean.summary = redact_and_truncate(&clean.summary, MAX_ERROR_CHARS);
        clean.label = truncate_chars(&clean.label, MAX_LABEL_CHARS);
        if clean.controller_id.as_deref().is_some_and(str::is_empty) {
            clean.controller_id = None;
        }
        self.workers.insert(clean.worker_id.clone(), clean);
        self.refresh_active_session_counts();
        Ok(())
    }

    pub fn host_status(&self, host_id: &str) -> Option<FleetHostStatus> {
        let entry = self.hosts.get(host_id)?;
        let snap = self
            .reconnect
            .host(host_id)
            .map(HostReconnectMachine::snapshot);
        let (phase, reconnect_attempt, missed_probes, mitm_alert) =
            snap.as_ref()
                .map_or((ConnectionPhase::Disconnected, 0, 0, false), |s| {
                    (
                        s.phase,
                        s.attempt,
                        s.missed_probes,
                        s.state.is_halted_for_mitm(),
                    )
                });
        let last_error = snap
            .and_then(|s| s.last_error)
            .map(|e| redact_and_truncate(&e, MAX_ERROR_CHARS))
            .or_else(|| entry.last_error_override.clone());
        let p = &entry.profile;
        Some(FleetHostStatus {
            host_id: p.host_id.clone(),
            label: p.label.clone(),
            alias: p.alias.clone(),
            hostname: p.hostname.clone(),
            port: p.port,
            user: p.user.clone().unwrap_or_default(),
            phase,
            rtt_ms: entry.rtt_ms,
            reconnect_attempt,
            missed_probes,
            active_sessions: entry.active_sessions,
            last_error,
            mitm_alert,
            source: p.source,
            default_cwd: p.default_cwd.clone(),
            tags: p.tags.clone(),
        })
    }

    pub fn host_statuses(&self) -> Vec<FleetHostStatus> {
        self.hosts
            .keys()
            .filter_map(|id| self.host_status(id))
            .collect()
    }

    pub fn fleet_summaries(&self) -> Vec<RemoteHostSummary> {
        self.host_statuses()
            .into_iter()
            .map(|s| s.to_remote_host_summary())
            .collect()
    }

    /// Publish remote host health and headless worker nodes/edges into `AgentGraphSnapshot` v1.
    pub fn publish_to_agent_graph(&self, snapshot: &mut AgentGraphSnapshot, generated_ms: u64) {
        snapshot.schema_version = AGENT_GRAPH_SCHEMA_VERSION;
        snapshot.generated_ms = snapshot.generated_ms.max(generated_ms);
        let mut agent_index: BTreeMap<String, usize> = snapshot
            .agents
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.clone(), i))
            .collect();
        let mut edge_index: BTreeMap<(String, String, AgentEdgeKind), usize> = snapshot
            .edges
            .iter()
            .enumerate()
            .map(|(i, e)| ((e.from.clone(), e.to.clone(), e.kind), i))
            .collect();
        let mut add_node = |node: AgentNodeDto, overwrite: bool| {
            if let Some(&i) = agent_index.get(&node.id) {
                if overwrite {
                    snapshot.agents[i] = node;
                }
            } else if snapshot.agents.len() < MAX_GRAPH_NODES {
                agent_index.insert(node.id.clone(), snapshot.agents.len());
                snapshot.agents.push(node);
            }
        };
        let mut add_edge = |edge: AgentEdgeDto| {
            let key = (edge.from.clone(), edge.to.clone(), edge.kind);
            if let Some(&i) = edge_index.get(&key) {
                snapshot.edges[i] = edge;
            } else if snapshot.edges.len() < MAX_GRAPH_EDGES {
                edge_index.insert(key, snapshot.edges.len());
                snapshot.edges.push(edge);
            }
        };

        for status in self.host_statuses() {
            add_node(
                AgentNodeDto {
                    id: format!("{INFRA_HOST_NODE_PREFIX}{}", status.host_id),
                    label: status.label.clone(),
                    kind: AgentKind::Shell,
                    runtime_mode: AgentRuntimeMode::RemoteSsh,
                    host: display_host(&status),
                    cwd: status.default_cwd.clone().unwrap_or_default(),
                    worktree: "main".to_owned(),
                    status: host_agent_status(&status),
                    summary: format_host_summary(&status),
                    attention: u32::from(status.mitm_alert),
                    heartbeat_ms: generated_ms,
                    ..Default::default()
                },
                true,
            );
        }

        for worker in self.workers.values() {
            let host_status = self.host_status(&worker.host_id);
            let (effective_status, host_label, attention, summary) =
                worker_graph_state(worker, host_status.as_ref());

            if let Some(cid) = worker.controller_id.as_deref() {
                add_node(
                    AgentNodeDto {
                        id: cid.to_owned(),
                        label: cid.to_owned(),
                        kind: AgentKind::ZenpiHeadless,
                        host: "local".to_owned(),
                        cwd: snapshot.project_root.clone(),
                        worktree: "main".to_owned(),
                        status: AgentStatus::Running,
                        summary: "fleet controller".to_owned(),
                        heartbeat_ms: generated_ms,
                        ..Default::default()
                    },
                    false,
                );
                let edge_label = match &host_status {
                    Some(hs) if hs.mitm_alert => format!("{host_label} (mitm)"),
                    Some(hs)
                        if hs.reconnect_attempt > 0 && hs.phase != ConnectionPhase::Connected =>
                    {
                        format!("{host_label} (retry #{})", hs.reconnect_attempt)
                    }
                    Some(FleetHostStatus {
                        rtt_ms: Some(rtt), ..
                    }) => {
                        format!("{host_label} ({rtt}ms)")
                    }
                    _ => host_label.clone(),
                };
                add_edge(AgentEdgeDto {
                    from: cid.to_owned(),
                    to: worker.worker_id.clone(),
                    kind: worker.edge_kind,
                    label: edge_label,
                    pending_messages: 0,
                });
            }

            add_node(
                AgentNodeDto {
                    id: worker.worker_id.clone(),
                    label: worker.label.clone(),
                    kind: AgentKind::ZenpiHeadless,
                    runtime_mode: AgentRuntimeMode::RemoteSsh,
                    host: host_label,
                    cwd: worker.cwd.clone(),
                    worktree: worker.worktree.clone(),
                    status: effective_status,
                    summary: redact_and_truncate(&summary, MAX_ERROR_CHARS),
                    attention,
                    heartbeat_ms: worker.heartbeat_ms.max(generated_ms),
                    session_ref: worker.session_ref.clone(),
                    block_id: None,
                },
                true,
            );
            add_edge(AgentEdgeDto {
                from: format!("{INFRA_HOST_NODE_PREFIX}{}", worker.host_id),
                to: worker.worker_id.clone(),
                kind: AgentEdgeKind::SharedGoal,
                label: worker.from_sequence.map_or_else(
                    || INFRA_HOST_EDGE_TAG.to_owned(),
                    |seq| format!("{INFRA_HOST_EDGE_TAG} seq:{seq}"),
                ),
                pending_messages: 0,
            });
        }
    }

    pub fn to_agent_graph_snapshot(
        &self,
        project_root: &str,
        generated_ms: u64,
    ) -> AgentGraphSnapshot {
        let mut snapshot = AgentGraphSnapshot {
            project_root: project_root.to_owned(),
            generated_ms,
            ..Default::default()
        };
        self.publish_to_agent_graph(&mut snapshot, generated_ms);
        snapshot
    }

    pub fn to_logical_agent_graph_snapshot(
        &self,
        project_root: &str,
        generated_ms: u64,
    ) -> AgentGraphSnapshot {
        filter_logical_agent_graph(&self.to_agent_graph_snapshot(project_root, generated_ms))
    }

    pub fn partition_logical_agent_graph(
        &self,
        project_root: &str,
        generated_ms: u64,
    ) -> PartitionedAgentGraph {
        partition_agent_graph_with_options(
            &self.to_agent_graph_snapshot(project_root, generated_ms),
            &PartitionOptions::logical_only(),
        )
    }

    fn refresh_active_session_counts(&mut self) {
        let mut counts: BTreeMap<&str, u32> = BTreeMap::new();
        for worker in self.workers.values() {
            let count = counts.entry(worker.host_id.as_str()).or_insert(0);
            *count = count.saturating_add(1);
        }
        for (host_id, entry) in &mut self.hosts {
            entry.active_sessions = counts.get(host_id.as_str()).copied().unwrap_or(0);
        }
    }
}

/// Return `$HOME/.ssh/config` when `HOME` is set.
pub fn default_ssh_config_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".ssh").join("config"))
}

/// Discover and merge SSH hosts read-only from optional `~/.ssh/config` and JSON inventory.
pub fn discover_fleet_hosts(
    ssh_config_path: Option<&Path>,
    profile_path: Option<&Path>,
) -> Result<(SshConfig, Vec<HostProfile>), FleetError> {
    let config = ssh_config_path
        .map(load_ssh_config)
        .transpose()?
        .unwrap_or_default();
    let mut merged: BTreeMap<String, HostProfile> = config
        .aliases()
        .into_iter()
        .take(MAX_FLEET_HOSTS)
        .map(|a| {
            let p = HostProfile::from_resolved(config.resolve(&a), HostSource::SshConfig);
            (p.host_id.clone(), p)
        })
        .collect();
    if let Some(path) = profile_path {
        for profile in load_zenterm_profiles(path, Some(&config))? {
            if merged.len() >= MAX_FLEET_HOSTS && !merged.contains_key(&profile.host_id) {
                return Err(FleetError::HostLimit(MAX_FLEET_HOSTS));
            }
            merged.insert(profile.host_id.clone(), profile);
        }
    }
    Ok((config, merged.into_values().collect()))
}

/// Read-only loader for a `zenterm`-compatible host inventory JSON file.
/// Refuses symlinks, non-regular files, and files exceeding `MAX_INVENTORY_BYTES`.
pub fn load_zenterm_profiles(
    path: &Path,
    ssh_config: Option<&SshConfig>,
) -> Result<Vec<HostProfile>, FleetError> {
    let io_err = |source| FleetError::Io {
        path: path.to_path_buf(),
        source,
    };
    let meta = fs::symlink_metadata(path).map_err(io_err)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(FleetError::InvalidProfile(format!(
            "refusing non-regular inventory path `{}`",
            path.display()
        )));
    }
    if meta.len() > MAX_INVENTORY_BYTES as u64 {
        return Err(FleetError::Oversize {
            len: meta.len().min(usize::MAX as u64) as usize,
            max: MAX_INVENTORY_BYTES,
        });
    }
    let file = File::open(path).map_err(io_err)?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_INVENTORY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_err)?;
    parse_zenterm_profiles_bytes(&bytes, ssh_config)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawInventoryDoc {
    List(Vec<RawZentermHost>),
    Envelope {
        #[serde(default, alias = "profiles")]
        hosts: Vec<RawZentermHost>,
    },
}

/// Secret-free deserialization schema matching `zenterm`-compatible host
/// inventory JSON entries. Any credential/secret/password/passphrase/key
/// fields present in external files are ignored and never stored or logged.
#[derive(Deserialize)]
struct RawZentermHost {
    #[serde(default, alias = "host_id")]
    id: Option<String>,
    #[serde(default, alias = "name", alias = "display_name")]
    label: Option<String>,
    #[serde(default, alias = "ssh_alias")]
    alias: Option<String>,
    #[serde(default, alias = "host", alias = "address")]
    hostname: Option<String>,
    #[serde(default, alias = "username")]
    user: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    identity_file: Option<String>,
    #[serde(default)]
    identity_files: Vec<String>,
    #[serde(default, alias = "jump_host")]
    proxy_jump: Option<String>,
    #[serde(default, alias = "cwd", alias = "remote_path", alias = "project_path")]
    default_cwd: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    server_alive_interval: Option<u32>,
    #[serde(default)]
    server_alive_count_max: Option<u32>,
    #[serde(default)]
    connect_timeout: Option<u32>,
}

/// Parse bounded `zenterm`-compatible host inventory JSON bytes without
/// retaining or logging any secret/password fields.
pub fn parse_zenterm_profiles_bytes(
    bytes: &[u8],
    ssh_config: Option<&SshConfig>,
) -> Result<Vec<HostProfile>, FleetError> {
    if bytes.len() > MAX_INVENTORY_BYTES {
        return Err(FleetError::Oversize {
            len: bytes.len(),
            max: MAX_INVENTORY_BYTES,
        });
    }
    let raw_hosts = match serde_json::from_slice::<RawInventoryDoc>(bytes)
        .map_err(|err| FleetError::Json(err.to_string()))?
    {
        RawInventoryDoc::List(list) => list,
        RawInventoryDoc::Envelope { hosts } => hosts,
    };
    if raw_hosts.len() > MAX_FLEET_HOSTS {
        return Err(FleetError::HostLimit(MAX_FLEET_HOSTS));
    }

    let mut seen_ids = BTreeSet::new();
    let mut profiles = Vec::with_capacity(raw_hosts.len());
    for raw in raw_hosts {
        let profile = build_profile_from_raw(raw, ssh_config)?;
        if !seen_ids.insert(profile.host_id.clone()) {
            return Err(FleetError::InvalidProfile(format!(
                "duplicate host id `{}`",
                profile.host_id
            )));
        }
        profiles.push(profile);
    }
    Ok(profiles)
}

fn trim_opt(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn require_safe_word(value: &str, field: &str) -> Result<(), FleetError> {
    if !ssh_word_safe(value) {
        return Err(FleetError::InvalidProfile(format!(
            "disallowed {field} `{value}`"
        )));
    }
    Ok(())
}

fn opt_trimmed(s: &Option<String>) -> Option<&str> {
    trim_opt(s.as_deref())
}

fn build_profile_from_raw(
    raw: RawZentermHost,
    ssh_config: Option<&SshConfig>,
) -> Result<HostProfile, FleetError> {
    let lookup = opt_trimmed(&raw.alias)
        .or_else(|| opt_trimmed(&raw.id))
        .or_else(|| opt_trimmed(&raw.hostname))
        .ok_or_else(|| {
            FleetError::InvalidProfile("host entry requires alias, id, or hostname".to_owned())
        })?;
    require_safe_word(lookup, "host identifier")?;

    let mut resolved = ssh_config.map_or_else(
        || SshConfig::default().resolve(lookup),
        |cfg| cfg.resolve(lookup),
    );
    if let Some(h) = opt_trimmed(&raw.hostname) {
        resolved.hostname = h.to_owned();
    }
    if let Some(u) = opt_trimmed(&raw.user) {
        resolved.user = Some(u.to_owned());
    }
    if let Some(p) = raw.port {
        resolved.port = p;
    }
    if let Some(jump) = opt_trimmed(&raw.proxy_jump) {
        resolved.proxy_jump = (!jump.eq_ignore_ascii_case("none")).then(|| jump.to_owned());
    }
    let base_keys = std::mem::take(&mut resolved.identity_files);
    for path in raw
        .identity_file
        .iter()
        .chain(&raw.identity_files)
        .filter_map(|s| trim_opt(Some(s)))
        .map(expand_tilde)
        .chain(base_keys)
    {
        if !resolved.identity_files.contains(&path) {
            resolved.identity_files.push(path);
        }
    }
    let default_cwd = match opt_trimmed(&raw.default_cwd) {
        Some(c) if c.len() <= MAX_PATH_BYTES && !c.chars().any(char::is_control) => {
            Some(c.to_owned())
        }
        Some(_) => return Err(FleetError::InvalidProfile("invalid default_cwd".to_owned())),
        None => None,
    };
    resolved.alias = opt_trimmed(&raw.alias).unwrap_or(lookup).to_owned();
    if let Some(v) = raw.server_alive_interval {
        resolved.server_alive_interval = v;
    }
    if let Some(v) = raw.server_alive_count_max {
        resolved.server_alive_count_max = v;
    }
    if let Some(v) = raw.connect_timeout {
        resolved.connect_timeout = v;
    }

    let mut profile = HostProfile::from_resolved(resolved, HostSource::ZentermProfile);
    profile.host_id = opt_trimmed(&raw.id).unwrap_or(lookup).to_owned();
    profile.label = opt_trimmed(&raw.label).map_or_else(
        || profile.alias.clone(),
        |s| truncate_chars(s, MAX_LABEL_CHARS),
    );
    profile.default_cwd = default_cwd;
    profile.tags = raw
        .tags
        .into_iter()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
        .map(|t| truncate_chars(&t, MAX_TAG_CHARS))
        .take(MAX_HOST_TAGS)
        .collect();
    validate_profile(&profile)?;
    Ok(profile)
}

fn validate_profile(profile: &HostProfile) -> Result<(), FleetError> {
    let invalid = FleetError::InvalidProfile;
    require_safe_word(&profile.host_id, "host_id")?;
    require_safe_word(&profile.alias, "alias")?;
    validate_host(&profile.hostname).map_err(invalid)?;
    validate_host(&profile.resolved.hostname).map_err(invalid)?;
    if let Some(user) = &profile.user {
        validate_user(user).map_err(invalid)?;
    }
    if profile.port == 0 {
        return Err(invalid("port must be between 1 and 65535".to_owned()));
    }
    if let Some(jump) = &profile.proxy_jump {
        validate_proxy_jump(jump).map_err(invalid)?;
    }
    for key in &profile.identity_files {
        validate_local_path(key).map_err(invalid)?;
    }
    Ok(())
}

fn worker_graph_state(
    w: &RemoteWorkerNode,
    host_status: Option<&FleetHostStatus>,
) -> (AgentStatus, String, u32, String) {
    let Some(hs) = host_status else {
        return (
            AgentStatus::Disconnected,
            w.host_id.clone(),
            0,
            w.summary.clone(),
        );
    };
    let label = display_host(hs);
    let (status, attn, sum) = if hs.mitm_alert {
        let d = hs
            .last_error
            .as_deref()
            .unwrap_or("host key changed or revoked");
        (AgentStatus::Red, 1, format!("MITM alert on {label}: {d}"))
    } else if hs.phase != ConnectionPhase::Connected {
        let d = format_host_summary(hs);
        let s = if w.summary.is_empty() {
            d
        } else {
            format!("{} | {d}", w.summary)
        };
        (AgentStatus::Disconnected, 0, s)
    } else {
        let a = matches!(w.status, AgentStatus::Red | AgentStatus::WaitingApproval);
        (w.status, u32::from(a), w.summary.clone())
    };
    (status, label, attn, sum)
}

fn display_host(s: &FleetHostStatus) -> String {
    if s.alias.is_empty() {
        s.hostname.clone()
    } else {
        s.alias.clone()
    }
}

fn host_agent_status(s: &FleetHostStatus) -> AgentStatus {
    if s.mitm_alert {
        return AgentStatus::Red;
    }
    match s.phase {
        ConnectionPhase::Connected if s.active_sessions > 0 => AgentStatus::Running,
        ConnectionPhase::Connected => AgentStatus::Idle,
        ConnectionPhase::HostKeyPrompt => AgentStatus::WaitingApproval,
        _ => AgentStatus::Disconnected,
    }
}

fn format_host_summary(s: &FleetHostStatus) -> String {
    if s.mitm_alert {
        return s
            .last_error
            .clone()
            .unwrap_or_else(|| "MITM alert: host key changed or revoked".to_owned());
    }
    match s.phase {
        ConnectionPhase::Connected => s.rtt_ms.map_or_else(
            || "connected".to_owned(),
            |rtt| format!("connected ({rtt}ms)"),
        ),
        ConnectionPhase::Reconnecting {
            attempt,
            next_retry_ms,
        } => match &s.last_error {
            Some(err) => format!("backoff #{attempt} (next {next_retry_ms}ms): {err}"),
            None => format!("backoff #{attempt} (next {next_retry_ms}ms)"),
        },
        ConnectionPhase::Failed => s
            .last_error
            .as_deref()
            .map_or_else(|| "failed".to_owned(), |err| format!("failed: {err}")),
        ConnectionPhase::Disconnected => s
            .last_error
            .clone()
            .unwrap_or_else(|| "disconnected".to_owned()),
        ConnectionPhase::Connecting => "connecting".to_owned(),
        ConnectionPhase::Handshaking => "handshaking".to_owned(),
        ConnectionPhase::HostKeyPrompt => "host key confirmation required".to_owned(),
    }
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn redact_and_truncate(value: &str, max_chars: usize) -> String {
    truncate_chars(&redact_text(value, &[]), max_chars)
}
