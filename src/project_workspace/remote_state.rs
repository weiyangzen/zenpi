//! Remote workspace receipts, event acknowledgements, and quota/worktree intents.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::directory_id;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RemoteWorkspaceState {
    pub(super) receipts: Vec<WorkspaceReceipt>,
    #[serde(default)]
    pub(super) cancel_receipts: Vec<CancelReceipt>,
    #[serde(default)]
    pub(super) steer_receipts: Vec<CancelReceipt>,
    #[serde(default)]
    pub(super) approval_receipts: Vec<ApprovalReceipt>,
    #[serde(default)]
    pub(super) prompt_bindings: Vec<PromptBinding>,
    #[serde(default)]
    pub(super) event_acks: Vec<EventAck>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EventAck {
    pub(super) device_id: String,
    pub(super) project_id: String,
    pub(super) cursor: crate::remote::protocol::EventCursor,
}
impl EventAck {
    pub(super) fn valid(&self) -> bool {
        [&self.device_id, &self.project_id].iter().all(|id| {
            id.len() == 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }) && crate::remote::auth::valid_identifier(&self.cursor.session_id)
    }
}
impl RemoteWorkspaceState {
    pub(super) fn to_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|e| e.to_string())
    }
    /// Strict bounds and identity checks for state loaded from disk.
    pub(super) fn validate(&self, revision: u64) -> Result<(), String> {
        let mut receipt_ids = BTreeSet::new();
        if self.receipts.len() > 128
            || self.receipts.iter().any(|receipt| {
                !receipt.valid(revision)
                    || !receipt_ids.insert((&receipt.device_id, &receipt.request_id))
            })
        {
            return Err("invalid remote workspace receipts".into());
        }
        for receipt in &self.receipts {
            if let Some(intent) = &receipt.quota_intent {
                let base = &intent
                    .before
                    .tabs
                    .first()
                    .ok_or("missing quota intent main tab")?
                    .root;
                intent.validate(receipt, base)?;
            }
            if let Some(intent) = &receipt.worktree_intent {
                // A later project close must not discard its deduplication
                // intent or make the entire owner checkpoint unreadable.
                let base = &intent
                    .before
                    .tabs
                    .first()
                    .ok_or("missing intent main tab")?
                    .root;
                intent.validate(receipt, base)?;
            }
        }
        if self.cancel_receipts.len() > 128
            || self.cancel_receipts.iter().any(|receipt| {
                !receipt.valid() || !receipt_ids.insert((&receipt.device_id, &receipt.request_id))
            })
        {
            return Err("invalid remote cancellation receipts".into());
        }
        if self.approval_receipts.len() > 128
            || self.approval_receipts.iter().any(|receipt| {
                !receipt.valid()
                    || !receipt_ids
                        .insert((&receipt.binding.device_id, &receipt.binding.request_id))
            })
        {
            return Err("invalid remote approval receipts".into());
        }
        if self.steer_receipts.len() > 128
            || self.steer_receipts.iter().any(|receipt| {
                !receipt.valid() || !receipt_ids.insert((&receipt.device_id, &receipt.request_id))
            })
        {
            return Err("invalid remote steering receipts".into());
        }
        if self.prompt_bindings.len() > 128
            || self.prompt_bindings.iter().any(|binding| {
                !binding.valid() || !receipt_ids.insert((&binding.device_id, &binding.request_id))
            })
        {
            return Err("invalid remote prompt bindings".into());
        }
        let mut ack_ids = std::collections::BTreeSet::new();
        if self.event_acks.len() > 128
            || self.event_acks.iter().any(|ack| {
                !ack.valid()
                    || !ack_ids.insert((&ack.device_id, &ack.project_id, &ack.cursor.session_id))
            })
        {
            return Err("invalid remote event acknowledgements".into());
        }
        Ok(())
    }
    pub(super) fn import_prompt_journals(
        &mut self,
        sessions: &std::collections::BTreeMap<String, PathBuf>,
    ) -> Result<bool, String> {
        let mut bindings = self.prompt_bindings.clone();
        for (project, path) in sessions {
            let session =
                crate::session::SessionStore::open_existing(path).map_err(|e| e.to_string())?;
            for event in session.events().iter().filter(|event| {
                matches!(
                    event["type"].as_str(),
                    Some(
                        "remote_prompt_admission_v1"
                            | "remote_worker_admission_v1"
                            | "remote_model_admission_v1"
                            | "remote_reasoning_admission_v1"
                            | "remote_resources_admission_v1"
                            | "remote_terminal_admission_v1"
                            | "remote_session_name_admission_v1"
                    )
                )
            }) {
                let binding = PromptBinding {
                    operation: if event["type"] == "remote_model_admission_v1" {
                        crate::remote::protocol::Operation::ModelSelect
                    } else if event["type"] == "remote_reasoning_admission_v1" {
                        crate::remote::protocol::Operation::ReasoningSelect
                    } else if event["type"] == "remote_resources_admission_v1" {
                        crate::remote::protocol::Operation::ResourcesReload
                    } else if event["type"] == "remote_session_name_admission_v1" {
                        crate::remote::protocol::Operation::SessionRename
                    } else if event["type"] == "remote_terminal_admission_v1" {
                        serde_json::from_value(event["operation"].clone())
                            .map_err(|_| "invalid terminal operation")?
                    } else {
                        crate::remote::protocol::Operation::Prompt
                    },
                    device_id: event["device_id"]
                        .as_str()
                        .ok_or("invalid legacy prompt device")?
                        .into(),
                    request_id: event["request_id"]
                        .as_str()
                        .ok_or("invalid legacy prompt ID")?
                        .into(),
                    fingerprint: event["fingerprint"]
                        .as_str()
                        .ok_or("invalid legacy prompt fingerprint")?
                        .into(),
                    project_id: project.clone(),
                    session_id: session.session_id().into(),
                };
                if !binding.valid() {
                    return Err("invalid legacy prompt binding".into());
                }
                if let Some(old) = bindings.iter().find(|old| {
                    old.device_id == binding.device_id && old.request_id == binding.request_id
                }) {
                    if old != &binding {
                        return Err("legacy prompt binding conflict".into());
                    }
                } else {
                    let collision = self.receipts.iter().any(|r| {
                        r.device_id == binding.device_id && r.request_id == binding.request_id
                    }) || self.cancel_receipts.iter().any(|r| {
                        r.device_id == binding.device_id && r.request_id == binding.request_id
                    }) || self.approval_receipts.iter().any(|r| {
                        r.binding.device_id == binding.device_id
                            && r.binding.request_id == binding.request_id
                    }) || self.steer_receipts.iter().any(|r| {
                        r.device_id == binding.device_id && r.request_id == binding.request_id
                    });
                    if bindings.len() >= 128 || collision {
                        return Err("legacy prompt identity conflict or capacity".into());
                    }
                    bindings.push(binding);
                }
            }
        }
        let changed = bindings != self.prompt_bindings;
        self.prompt_bindings = bindings;
        Ok(changed)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PromptBinding {
    #[serde(
        default = "prompt_operation",
        skip_serializing_if = "is_prompt_operation"
    )]
    pub(super) operation: crate::remote::protocol::Operation,
    pub(super) device_id: String,
    pub(super) request_id: String,
    pub(super) fingerprint: String,
    pub(super) project_id: String,
    pub(super) session_id: String,
}
pub(super) fn prompt_operation() -> crate::remote::protocol::Operation {
    crate::remote::protocol::Operation::Prompt
}
pub(super) fn is_prompt_operation(operation: &crate::remote::protocol::Operation) -> bool {
    *operation == prompt_operation()
}
impl PromptBinding {
    pub(super) fn valid(&self) -> bool {
        use crate::remote::auth::valid_identifier;
        let hex = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        matches!(
            self.operation,
            crate::remote::protocol::Operation::Prompt
                | crate::remote::protocol::Operation::ModelSelect
                | crate::remote::protocol::Operation::ReasoningSelect
                | crate::remote::protocol::Operation::ResourcesReload
                | crate::remote::protocol::Operation::SessionRename
                | crate::remote::protocol::Operation::TerminalOpen
                | crate::remote::protocol::Operation::TerminalInput
                | crate::remote::protocol::Operation::TerminalResize
        ) && hex(&self.device_id)
            && hex(&self.fingerprint)
            && hex(&self.project_id)
            && valid_identifier(&self.request_id)
            && valid_identifier(&self.session_id)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApprovalReceipt {
    pub(super) binding: CancelReceipt,
    pub(super) digest: String,
    pub(super) decision: crate::approval::ApprovalDecision,
}
impl ApprovalReceipt {
    pub(super) fn valid(&self) -> bool {
        self.binding.valid()
            && self.digest.len() == 64
            && self
                .digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }
    pub(super) fn result(&self) -> serde_json::Value {
        let mut result = self.binding.result();
        if result.is_object() {
            result["digest"] = serde_json::json!(self.digest);
            result["decision"] = serde_json::json!(self.decision);
        }
        result
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CancelReceipt {
    pub(super) device_id: String,
    pub(super) request_id: String,
    pub(super) fingerprint: String,
    pub(super) project_id: String,
    pub(super) session_id: String,
    pub(super) target_request_id: String,
    pub(super) state: crate::remote::protocol::ExecutionState,
    pub(super) code: Option<crate::remote::protocol::ErrorCode>,
}
impl CancelReceipt {
    pub(super) fn valid(&self) -> bool {
        use crate::remote::{auth::valid_identifier, protocol::ExecutionState};
        let hex = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
        };
        hex(&self.device_id)
            && hex(&self.fingerprint)
            && hex(&self.project_id)
            && valid_identifier(&self.request_id)
            && valid_identifier(&self.session_id)
            && valid_identifier(&self.target_request_id)
            && match self.state {
                ExecutionState::UnknownOutcome | ExecutionState::Accepted => self.code.is_none(),
                ExecutionState::Failed => {
                    self.code == Some(crate::remote::protocol::ErrorCode::Busy)
                }
                _ => false,
            }
    }
    pub(super) fn result(&self) -> serde_json::Value {
        if self.state == crate::remote::protocol::ExecutionState::Accepted {
            serde_json::json!({"request_id":self.request_id,"target_request_id":self.target_request_id,
                "project_id":self.project_id,"session_id":self.session_id})
        } else {
            serde_json::Value::Null
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspaceReceipt {
    pub(super) device_id: String,
    pub(super) request_id: String,
    pub(super) fingerprint: String,
    pub(super) result: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) worktree_intent: Option<WorktreeIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) quota_intent: Option<QuotaIntent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct QuotaIntent {
    pub(super) request: crate::remote::protocol::Envelope,
    pub(super) before: crate::worktree::subtab::SubtabState,
    pub(super) candidate: crate::worktree::subtab::SubtabState,
}
impl QuotaIntent {
    pub(super) fn validate(&self, receipt: &WorkspaceReceipt, base: &Path) -> Result<(), String> {
        use crate::remote::protocol::{Message, Operation};
        let request = &self.request;
        request.validate().map_err(|error| error.to_string())?;
        let project = request
            .project_id
            .as_deref()
            .ok_or("missing quota intent project")?;
        let hex = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        if request.id.as_deref() != Some(receipt.request_id.as_str())
            || format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(request).map_err(|error| error.to_string())?)
            ) != receipt.fingerprint
            || directory_id(base).as_str() != project
            || request.expected_revision.is_none()
            || !request.required_owner.as_deref().is_some_and(hex)
            || request.session_id.is_none()
            || request.turn_id.is_some()
            || request.sequence.is_some()
        {
            return Err("invalid quota intent identity or owner binding".into());
        }
        self.before.validate(project, base)?;
        let Message::Request {
            operation: Operation::SetConcurrency,
            arguments,
        } = &request.payload
        else {
            return Err("invalid quota intent command".into());
        };
        let args = arguments
            .as_object()
            .ok_or("invalid quota intent arguments")?;
        if args.len() != 3
            || args
                .get("subtab_revision")
                .and_then(serde_json::Value::as_u64)
                != Some(self.before.revision)
        {
            return Err("invalid quota intent revision or fields".into());
        }
        let id = args
            .get("subtab_id")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing quota subtab")?;
        let count = args
            .get("concurrency")
            .and_then(serde_json::Value::as_u64)
            .filter(|value| (1..=64).contains(value))
            .ok_or("invalid quota intent limit")?;
        let mut expected = self.before.set_concurrency(id, count as u16)?;
        expected.revision = self
            .before
            .revision
            .checked_add(1)
            .ok_or("quota intent revision exhausted")?;
        if expected != self.candidate {
            return Err("quota intent candidate differs from command".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorktreeIntent {
    pub(super) request: crate::remote::protocol::Envelope,
    pub(super) before: crate::worktree::subtab::SubtabState,
    pub(super) candidate: crate::worktree::subtab::SubtabState,
    pub(super) path: PathBuf,
    pub(super) branch: Option<String>,
}
impl WorktreeIntent {
    pub(super) fn validate(&self, receipt: &WorkspaceReceipt, base: &Path) -> Result<(), String> {
        use crate::remote::protocol::{Message, Operation};
        let request = &self.request;
        request.validate().map_err(|e| e.to_string())?;
        let project = request
            .project_id
            .as_deref()
            .ok_or("missing Git intent project")?;
        if request.id.as_deref() != Some(receipt.request_id.as_str())
            || format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(request).map_err(|e| e.to_string())?)
            ) != receipt.fingerprint
        {
            return Err("Git intent identity disagrees with reservation".into());
        }
        self.before.validate(project, base)?;
        if directory_id(base).as_str() != project
            || request.expected_revision.is_none()
            || request.required_owner.as_deref().is_none_or(|owner| {
                owner.len() != 64
                    || !owner
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
            || request.session_id.is_none()
        {
            return Err("invalid Git intent project or owner binding".into());
        }
        let Message::Request {
            operation,
            arguments,
        } = &request.payload
        else {
            return Err("invalid Git intent command".into());
        };
        let args = arguments
            .as_object()
            .ok_or("invalid Git intent arguments")?;
        if args
            .get("subtab_revision")
            .and_then(serde_json::Value::as_u64)
            != Some(self.before.revision)
        {
            return Err("Git intent revision disagrees with command".into());
        }
        let mut expected = match (&self.branch, operation) {
            (Some(branch), Operation::SubtabAdd)
                if args.len() == 3
                    && args.get("kind").and_then(serde_json::Value::as_str) == Some("worktree")
                    && args.get("name").and_then(serde_json::Value::as_str)
                        == Some(branch.as_str()) =>
            {
                self.before
                    .plan_worktree(project, base, &self.path, branch)?
            }
            (None, Operation::SubtabClose) if args.len() == 2 => {
                let id = args
                    .get("subtab_id")
                    .and_then(serde_json::Value::as_str)
                    .ok_or("missing removed tab")?;
                let tab = self
                    .before
                    .tabs
                    .iter()
                    .find(|tab| tab.id == id)
                    .ok_or("unknown removed tab")?;
                if tab.kind != crate::worktree::subtab::SubtabKind::Worktree
                    || tab.root != self.path
                {
                    return Err("Git removal intent target disagrees with tab".into());
                }
                self.before.close_secondary(id)?
            }
            _ => return Err("unsupported Git intent".into()),
        };
        expected.revision = self
            .before
            .revision
            .checked_add(1)
            .ok_or("Git intent revision exhausted")?;
        if expected != self.candidate {
            return Err("Git intent candidate differs from command".into());
        }
        Ok(())
    }
}
impl WorkspaceReceipt {
    pub(super) fn valid(&self, revision: u64) -> bool {
        let hex = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
        };
        if self.result.is_null() {
            // A durable side-effect reservation is deliberately not a success.
            return crate::remote::auth::valid_identifier(&self.request_id)
                && hex(&self.device_id)
                && hex(&self.fingerprint)
                && !(self.worktree_intent.is_some() && self.quota_intent.is_some());
        }
        if self.worktree_intent.is_some() || self.quota_intent.is_some() {
            return false;
        }
        let Some(result) = self.result.as_object() else {
            return false;
        };
        crate::remote::auth::valid_identifier(&self.request_id)
            && hex(&self.device_id)
            && hex(&self.fingerprint)
            && (result.len() == 3
                || (result.len() == 7
                    && result.get("request_id").and_then(serde_json::Value::as_str)
                        == Some(self.request_id.as_str())
                    && result
                        .get("project_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(hex)
                    && ["old_session_id", "new_session_id"].iter().all(|key| {
                        result
                            .get(*key)
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(crate::remote::auth::valid_identifier)
                    })
                    && result["old_session_id"] != result["new_session_id"])
                || (result.len() == 6
                    && result
                        .get("project_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(hex)
                    && result
                        .get("active_subtab_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(hex)
                    && result
                        .get("subtab_revision")
                        .and_then(serde_json::Value::as_u64)
                        .is_some_and(|v| v > 0)))
            && result
                .get("workspace_revision")
                .and_then(serde_json::Value::as_u64)
                .is_some_and(|v| v > 0 && v <= revision)
            && result
                .get("required_owner")
                .and_then(serde_json::Value::as_str)
                .is_some_and(hex)
            && result
                .get("active_project_id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(hex)
    }
}
