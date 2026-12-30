//! Pure `#![forbid(unsafe_code)]` `BtwContract v1` shared across TUI, `--solo`,
//! zero-Tokio intra-process `/btw` (`src/core/btw.rs`), and remote headless SSH
//! `/btw` routing (`ZPO-006`).
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::synergy::profile::{ApprovalLevel, EffectiveProfile};

/// Schema version for `BtwContract v1`.
pub const BTW_CONTRACT_SCHEMA_VERSION: u32 = 1;
/// Hard concurrency permit cap for zero-Tokio intra-process `/btw` (`Condvar(16)`).
pub const BTW_MAX_CONCURRENT_PERMITS: usize = 16;
/// Bounded custom OS thread stack size (`128 KiB` -> `~24-32 KiB` faulted PSS).
pub const BTW_WORKER_STACK_BYTES: usize = 128 * 1024;
/// Maximum byte length of a `/btw` side question.
pub const MAX_BTW_QUESTION_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BtwContractError {
    #[error("unsupported btw schema version {found} (expected {expected})")]
    SchemaVersion { found: u32, expected: u32 },
    #[error("btw request_id or parent_session_id is invalid")]
    InvalidIdentifier,
    #[error("btw question is empty or exceeds {MAX_BTW_QUESTION_BYTES} bytes")]
    InvalidQuestion,
    #[error("intra-process /btw is strictly read-only (refused approval level {0:?})")]
    NonReadOnlyRefused(ApprovalLevel),
}

/// Execution isolation tier chosen by the two-tier `/btw` engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BtwExecutionTier {
    /// Read-only `/btw` running on a bounded `128 KiB`-stack OS thread behind
    /// `Condvar(16)`, sharing `Arc<LineageSnapshot>` + `ureq::Agent` pool.
    #[default]
    IntraProcessReadOnly,
    /// Mutating `dag_spawn` worker process sharing parent `PROT_READ` extents.
    ProcessIsolatedDag,
    /// Remote `ssh://` workspace `/btw` routed over LF-JSONL headless transport (`0` local `mmap`).
    RemoteHeadlessJsonl,
}

/// Lifecycle state of an ephemeral `/btw` side-branch request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BtwStatus {
    Queued,
    Streaming,
    Completed,
    Cancelled,
    Failed,
}

/// Canonical request contract for ephemeral read-only `/btw <question>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BtwRequest {
    pub schema_version: u32,
    pub request_id: String,
    pub parent_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_leaf_node_id: Option<u32>,
    pub question: String,
    #[serde(default)]
    pub pin_prefix: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub approval_level: ApprovalLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_profile: Option<EffectiveProfile>,
}

impl BtwRequest {
    pub fn new(
        request_id: impl Into<String>,
        parent_session_id: impl Into<String>,
        question: impl Into<String>,
    ) -> Self {
        Self {
            schema_version: BTW_CONTRACT_SCHEMA_VERSION,
            request_id: request_id.into(),
            parent_session_id: parent_session_id.into(),
            parent_leaf_node_id: None,
            question: question.into(),
            pin_prefix: true,
            max_output_tokens: None,
            approval_level: ApprovalLevel::ReadOnly,
            effective_profile: None,
        }
    }

    pub fn validate(&self) -> Result<(), BtwContractError> {
        if self.schema_version != BTW_CONTRACT_SCHEMA_VERSION {
            return Err(BtwContractError::SchemaVersion {
                found: self.schema_version,
                expected: BTW_CONTRACT_SCHEMA_VERSION,
            });
        }
        for id in [&self.request_id, &self.parent_session_id] {
            if id.trim().is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
                return Err(BtwContractError::InvalidIdentifier);
            }
        }
        if self.question.trim().is_empty() || self.question.len() > MAX_BTW_QUESTION_BYTES {
            return Err(BtwContractError::InvalidQuestion);
        }
        if self.approval_level != ApprovalLevel::ReadOnly {
            return Err(BtwContractError::NonReadOnlyRefused(self.approval_level));
        }
        Ok(())
    }
}

/// Telemetry emitted with every completed/cancelled `/btw` receipt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BtwMetrics {
    pub tier: BtwExecutionTier,
    pub shared_prefix_extents: usize,
    pub shared_prefix_entries: usize,
    pub shared_prefix_bytes: usize,
    pub stack_size_bytes: usize,
    pub spawn_to_wire_us: u64,
    pub cancelled: bool,
}

/// Streaming event emitted by an active `/btw` side-branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BtwEvent {
    Started {
        request_id: String,
        tier: BtwExecutionTier,
    },
    TextDelta {
        request_id: String,
        delta: String,
    },
    ReasoningDelta {
        request_id: String,
        delta: String,
    },
    Completed {
        request_id: String,
        answer: String,
    },
    Cancelled {
        request_id: String,
    },
    Failed {
        request_id: String,
        error: String,
    },
}

/// Terminal receipt for one `/btw` execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BtwReceipt {
    pub schema_version: u32,
    pub request_id: String,
    pub status: BtwStatus,
    pub answer: String,
    pub metrics: BtwMetrics,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
