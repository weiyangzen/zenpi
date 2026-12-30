//! Cross-project synergy platform contracts shared by TUI and SSH/Ops leaves.
//!
//! This module stays strictly terminal-independent and transport-independent:
//! leaves depend on these pure models and traits without importing one another.
#![forbid(unsafe_code)]

pub mod agent_graph;
pub mod bento;
pub mod bridge;
pub mod btw_contract;
pub mod durable;
pub mod profile;
pub mod roslab_abi;
pub mod subagent;
pub mod tokens;

/// Pure `#![forbid(unsafe_code)]` `SlabABI v1` wire contract re-export (`ZPP-017`).
pub mod slab_abi {
    pub use crate::slab::abi::*;
}

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Shared synergy envelope schema version.
pub const SYNERGY_SCHEMA_VERSION: u32 = 1;

/// Connection lifecycle state exposed to UI surfaces without transport coupling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConnectionPhase {
    #[default]
    Disconnected,
    Connecting,
    Handshaking,
    HostKeyPrompt,
    Connected,
    Reconnecting {
        attempt: u32,
        next_retry_ms: u64,
    },
    Failed,
}

/// User decision on a host-key TOFU or mismatch challenge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostKeyDecision {
    AcceptOnce,
    TrustAndSave,
    Reject,
}

/// Fail-closed host-key verification prompt envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostKeyChallenge {
    pub host: String,
    pub port: u16,
    pub key_type: String,
    pub fingerprint_sha256: String,
    #[serde(default)]
    pub previous_fingerprint: Option<String>,
    pub is_mismatch: bool,
}

/// Transport-agnostic summary row for a configured remote host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteHostSummary {
    pub id: String,
    pub alias: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub phase: ConnectionPhase,
    #[serde(default)]
    pub latency_ms: Option<u64>,
    #[serde(default)]
    pub active_sessions: u32,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// Deterministic scene checkpoint restored after disconnect or crash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRecoverySnapshot {
    pub schema_version: u32,
    pub workspace_id: String,
    pub page_id: String,
    #[serde(default)]
    pub host_id: Option<String>,
    pub cwd: String,
    pub layout: bento::BentoLayoutSpec,
    #[serde(default)]
    pub pty_ids: Vec<String>,
    #[serde(default)]
    pub headless_sequences: BTreeMap<String, u64>,
    #[serde(default)]
    pub scrollback_tail: BTreeMap<String, String>,
    /// Resolved L0 -> L1 -> L2 profile persisted across disconnects so SSH
    /// reconnects preserve exact `approval_mode` and `tools_policy` (`ZPP-014`/`ZPO-006`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_profile: Option<profile::EffectiveProfile>,
    pub updated_ms: u64,
}

impl SessionRecoverySnapshot {
    pub fn validate(&self) -> Result<(), bento::BentoError> {
        if self.schema_version != SYNERGY_SCHEMA_VERSION {
            return Err(bento::BentoError::SchemaVersion {
                found: self.schema_version,
                expected: SYNERGY_SCHEMA_VERSION,
            });
        }
        if let Some(effective) = &self.effective_profile {
            effective
                .validate()
                .map_err(|err| bento::BentoError::Invalid(err.to_string()))?;
        }
        self.layout.validate()
    }
}

/// Errors produced by implementations of [`RemoteSessionPort`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RemoteSessionError {
    #[error("remote host `{0}` is not connected")]
    NotConnected(String),
    #[error("host key rejected for `{0}`")]
    HostKeyRejected(String),
    #[error("authentication failed: {0}")]
    AuthFailed(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("timeout: {0}")]
    Timeout(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
}

/// Abstract port allowing UI views to inspect/control remote sessions and
/// disconnect recovery without depending on any concrete transport module.
pub trait RemoteSessionPort: Send {
    fn phase(&self) -> ConnectionPhase;
    fn hosts(&self) -> Vec<RemoteHostSummary>;
    fn pending_host_key(&self) -> Option<HostKeyChallenge>;
    fn resolve_host_key(
        &mut self,
        challenge: &HostKeyChallenge,
        decision: HostKeyDecision,
    ) -> Result<(), RemoteSessionError>;
    fn connect(&mut self, host_id: &str) -> Result<ConnectionPhase, RemoteSessionError>;
    fn disconnect(&mut self, host_id: &str) -> Result<(), RemoteSessionError>;
    fn retry_now(&mut self, host_id: &str) -> Result<ConnectionPhase, RemoteSessionError>;
    fn capture_recovery(&self) -> Option<SessionRecoverySnapshot>;
    fn resume_from_snapshot(
        &mut self,
        snapshot: &SessionRecoverySnapshot,
    ) -> Result<(), RemoteSessionError>;
}

/// Upper bound on a parsed remote workspace specification string.
pub const MAX_REMOTE_WORKSPACE_SPEC_BYTES: usize = 2 * 1024;

/// Validation error returned by [`RemoteWorkspaceSpec::parse`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RemoteSpecError {
    #[error("remote workspace spec is empty, too long, or malformed")]
    InvalidSpec,
}

/// Transport-agnostic remote workspace specification (`ssh://[user@]host[:port]/path`,
/// `[user@]host:/path`, or `[user@][ipv6]:/path`, plus optional `?identity=<key>`).
///
/// Shared by both TUI and transport leaves via `src/synergy` without creating any
/// leaf-to-leaf coupling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteWorkspaceSpec {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<std::path::PathBuf>,
    pub path: String,
}

impl RemoteWorkspaceSpec {
    /// Heuristic check for whether a user-entered target string looks like a
    /// remote workspace spec rather than a local filesystem path.
    pub fn looks_remote(spec: &str) -> bool {
        let spec = spec.trim();
        spec.starts_with("ssh://")
            || spec.starts_with('[')
            || (spec.contains('@') && spec.contains(':'))
            || spec
                .split_once(':')
                .is_some_and(|(host, _)| !host.contains('/') && !host.contains('\\'))
    }

    pub fn display(&self) -> String {
        let user = self
            .user
            .as_deref()
            .map(|u| format!("{u}@"))
            .unwrap_or_default();
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("{user}{host}{port}:{}", self.path)
    }

    pub fn parse(spec: &str) -> Result<Self, RemoteSpecError> {
        let spec = spec.trim();
        if spec.is_empty() || spec.len() > MAX_REMOTE_WORKSPACE_SPEC_BYTES {
            return Err(RemoteSpecError::InvalidSpec);
        }
        let (body, identity) = match spec.split_once("?identity=") {
            Some((body, key)) => (body, Some(std::path::PathBuf::from(key))),
            None => (spec, None),
        };
        if let Some(rest) = body.strip_prefix("ssh://") {
            let (authority, path) = rest.split_once('/').ok_or(RemoteSpecError::InvalidSpec)?;
            let (user, host_port) = match authority.rsplit_once('@') {
                Some((user, host_port)) => {
                    if user.is_empty() {
                        return Err(RemoteSpecError::InvalidSpec);
                    }
                    (Some(user.to_owned()), host_port)
                }
                None => (None, authority),
            };
            let (host, port) = parse_remote_host_port(host_port)?;
            return Ok(Self {
                host,
                user,
                port,
                identity,
                path: format!("/{path}"),
            });
        }
        let (user, host_and_path) = match body.split_once('@') {
            Some((u, rest)) if !u.contains(':') && !u.contains('/') && !u.contains('[') => {
                if u.is_empty() {
                    return Err(RemoteSpecError::InvalidSpec);
                }
                (Some(u.to_owned()), rest)
            }
            _ => (None, body),
        };
        let (host, path) = if let Some(rest) = host_and_path.strip_prefix('[') {
            let (host, after) = rest.split_once(']').ok_or(RemoteSpecError::InvalidSpec)?;
            let path = after
                .strip_prefix(':')
                .ok_or(RemoteSpecError::InvalidSpec)?;
            (host, path)
        } else {
            host_and_path
                .split_once(':')
                .ok_or(RemoteSpecError::InvalidSpec)?
        };
        if host.is_empty() || path.is_empty() {
            return Err(RemoteSpecError::InvalidSpec);
        }
        Ok(Self {
            host: host.to_owned(),
            user,
            port: None,
            identity,
            path: path.to_owned(),
        })
    }
}

fn parse_remote_host_port(input: &str) -> Result<(String, Option<u16>), RemoteSpecError> {
    if let Some(rest) = input.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or(RemoteSpecError::InvalidSpec)?;
        if host.is_empty() {
            return Err(RemoteSpecError::InvalidSpec);
        }
        let port = if after.is_empty() {
            None
        } else {
            let p = after
                .strip_prefix(':')
                .ok_or(RemoteSpecError::InvalidSpec)?
                .parse::<u16>()
                .map_err(|_| RemoteSpecError::InvalidSpec)?;
            Some(p)
        };
        return Ok((host.to_owned(), port));
    }
    if let Some((host, port_str)) = input.rsplit_once(':') {
        if host.is_empty() {
            return Err(RemoteSpecError::InvalidSpec);
        }
        let port = port_str
            .parse::<u16>()
            .map_err(|_| RemoteSpecError::InvalidSpec)?;
        return Ok((host.to_owned(), Some(port)));
    }
    if input.is_empty() {
        return Err(RemoteSpecError::InvalidSpec);
    }
    Ok((input.to_owned(), None))
}
