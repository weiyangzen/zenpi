//! Remote prompt bindings, event acks, steer/cancel/approval receipts, and workspace publishing.

use super::remote_state::{
    ApprovalReceipt, CancelReceipt, EventAck, PromptBinding, WorkspaceReceipt,
};
use super::{ProjectOwnerPool, ProjectWorkspace};

impl ProjectOwnerPool {
    pub(crate) fn prompt_binding(
        &self,
        device: &str,
        request: &str,
        fingerprint: &str,
    ) -> Result<bool, crate::remote::protocol::ErrorCode> {
        self.owner_request_binding(
            device,
            request,
            fingerprint,
            crate::remote::protocol::Operation::Prompt,
        )
    }
    pub(crate) fn owner_request_binding(
        &self,
        device: &str,
        request: &str,
        fingerprint: &str,
        operation: crate::remote::protocol::Operation,
    ) -> Result<bool, crate::remote::protocol::ErrorCode> {
        use crate::remote::protocol::ErrorCode;
        self.reject_steer_identity(device, request)?;
        if self
            .remote_workspace
            .receipts
            .iter()
            .any(|r| r.device_id == device && r.request_id == request)
            || self
                .remote_workspace
                .cancel_receipts
                .iter()
                .any(|r| r.device_id == device && r.request_id == request)
            || self
                .remote_workspace
                .approval_receipts
                .iter()
                .any(|r| r.binding.device_id == device && r.binding.request_id == request)
        {
            return Err(ErrorCode::RequestIdConflict);
        }
        match self
            .remote_workspace
            .prompt_bindings
            .iter()
            .find(|r| r.device_id == device && r.request_id == request)
        {
            Some(r) if r.fingerprint == fingerprint && r.operation == operation => Ok(true),
            Some(_) => Err(ErrorCode::RequestIdConflict),
            None if self.remote_workspace.prompt_bindings.len() >= 128 => {
                Err(ErrorCode::ResourceLimit)
            }
            None => Ok(false),
        }
    }
    pub(crate) fn acknowledge_events(
        &mut self,
        device: &str,
        project: &str,
        cursor: &crate::remote::protocol::EventCursor,
    ) -> Result<crate::remote::protocol::EventCursor, crate::remote::protocol::ErrorCode> {
        use crate::remote::protocol::ErrorCode;
        let ack = EventAck {
            device_id: device.into(),
            project_id: project.into(),
            cursor: cursor.clone(),
        };
        if !ack.valid() {
            return Err(ErrorCode::InvalidRequest);
        }
        let mut remote = self.remote_workspace.clone();
        if let Some(existing) = remote.event_acks.iter_mut().find(|ack| {
            ack.device_id == device
                && ack.project_id == project
                && ack.cursor.session_id == cursor.session_id
        }) {
            if existing.cursor.next_sequence >= cursor.next_sequence {
                return Ok(existing.cursor.clone());
            }
            existing.cursor = cursor.clone();
        } else {
            if remote.event_acks.len() >= 128 {
                return Err(ErrorCode::ResourceLimit);
            }
            remote.event_acks.push(ack);
        }
        let bytes = self.core_bytes().map_err(|_| ErrorCode::InternalError)?;
        self.checkpoint
            .as_mut()
            .ok_or(ErrorCode::InvalidRequest)?
            .commit(
                &bytes,
                Some(&remote.to_bytes().map_err(|_| ErrorCode::InternalError)?),
            )
            .map_err(|_| ErrorCode::InternalError)?;
        self.remote_workspace = remote;
        Ok(cursor.clone())
    }

    pub(crate) fn bind_remote_prompt(
        &mut self,
        device: &str,
        request: &crate::remote::protocol::Envelope,
        fingerprint: &str,
    ) -> Result<(), String> {
        self.bind_owner_request(
            device,
            request,
            fingerprint,
            crate::remote::protocol::Operation::Prompt,
        )
    }
    pub(crate) fn bind_owner_request(
        &mut self,
        device: &str,
        request: &crate::remote::protocol::Envelope,
        fingerprint: &str,
        operation: crate::remote::protocol::Operation,
    ) -> Result<(), String> {
        let binding = PromptBinding {
            operation,
            device_id: device.into(),
            request_id: request.id.clone().ok_or("missing prompt ID")?,
            fingerprint: fingerprint.into(),
            project_id: request.project_id.clone().ok_or("missing prompt project")?,
            session_id: request.session_id.clone().ok_or("missing prompt session")?,
        };
        if !binding.valid() {
            return Err("invalid prompt binding".into());
        }
        if self
            .owner_request_binding(device, &binding.request_id, fingerprint, operation)
            .map_err(|_| "prompt identity conflict or capacity")?
        {
            return Ok(());
        }
        let mut remote = self.remote_workspace.clone();
        remote.prompt_bindings.push(binding);
        let bytes = self.core_bytes()?;
        self.checkpoint
            .as_mut()
            .ok_or("prompt requires durable checkpoint")?
            .commit(&bytes, Some(&remote.to_bytes()?))?;
        self.remote_workspace = remote;
        Ok(())
    }
    fn reject_prompt_identity(
        &self,
        device: &str,
        request: &str,
    ) -> Result<(), crate::remote::protocol::ErrorCode> {
        if self
            .remote_workspace
            .prompt_bindings
            .iter()
            .any(|r| r.device_id == device && r.request_id == request)
        {
            return Err(crate::remote::protocol::ErrorCode::RequestIdConflict);
        }
        Ok(())
    }
    pub(crate) fn workspace_receipt(
        &self,
        device: &str,
        request: &str,
        fingerprint: &str,
    ) -> Result<Option<serde_json::Value>, crate::remote::protocol::ErrorCode> {
        use crate::remote::protocol::ErrorCode;
        self.reject_steer_identity(device, request)?;
        self.reject_prompt_identity(device, request)?;
        if self
            .remote_workspace
            .approval_receipts
            .iter()
            .any(|receipt| {
                receipt.binding.device_id == device && receipt.binding.request_id == request
            })
        {
            return Err(ErrorCode::RequestIdConflict);
        }
        if self
            .remote_workspace
            .cancel_receipts
            .iter()
            .any(|receipt| receipt.device_id == device && receipt.request_id == request)
        {
            return Err(ErrorCode::RequestIdConflict);
        }
        match self
            .remote_workspace
            .receipts
            .iter()
            .find(|receipt| receipt.device_id == device && receipt.request_id == request)
        {
            Some(receipt) if receipt.fingerprint == fingerprint => Ok(Some(receipt.result.clone())),
            Some(_) => Err(ErrorCode::RequestIdConflict),
            None if self.remote_workspace.receipts.len() >= 128 => Err(ErrorCode::ResourceLimit),
            None => Ok(None),
        }
    }
    pub(crate) fn cancel_receipt(
        &self,
        device: &str,
        request: &str,
        fingerprint: &str,
    ) -> Result<
        Option<(
            crate::remote::protocol::ExecutionState,
            serde_json::Value,
            Option<crate::remote::protocol::ErrorCode>,
        )>,
        crate::remote::protocol::ErrorCode,
    > {
        use crate::remote::protocol::ErrorCode;
        self.reject_steer_identity(device, request)?;
        self.reject_prompt_identity(device, request)?;
        if self
            .remote_workspace
            .approval_receipts
            .iter()
            .any(|receipt| {
                receipt.binding.device_id == device && receipt.binding.request_id == request
            })
        {
            return Err(ErrorCode::RequestIdConflict);
        }
        if self
            .remote_workspace
            .receipts
            .iter()
            .any(|receipt| receipt.device_id == device && receipt.request_id == request)
        {
            return Err(ErrorCode::RequestIdConflict);
        }
        match self
            .remote_workspace
            .cancel_receipts
            .iter()
            .find(|receipt| receipt.device_id == device && receipt.request_id == request)
        {
            Some(receipt) if receipt.fingerprint == fingerprint => {
                Ok(Some((receipt.state, receipt.result(), receipt.code)))
            }
            Some(_) => Err(ErrorCode::RequestIdConflict),
            None if self.remote_workspace.cancel_receipts.len() >= 128 => {
                Err(ErrorCode::ResourceLimit)
            }
            None => Ok(None),
        }
    }
    pub(crate) fn approval_receipt(
        &self,
        device: &str,
        id: &str,
        fingerprint: &str,
    ) -> Result<
        Option<(
            crate::remote::protocol::ExecutionState,
            serde_json::Value,
            Option<crate::remote::protocol::ErrorCode>,
        )>,
        crate::remote::protocol::ErrorCode,
    > {
        use crate::remote::protocol::ErrorCode;
        self.reject_steer_identity(device, id)?;
        self.reject_prompt_identity(device, id)?;
        if self
            .remote_workspace
            .receipts
            .iter()
            .any(|r| r.device_id == device && r.request_id == id)
            || self
                .remote_workspace
                .cancel_receipts
                .iter()
                .any(|r| r.device_id == device && r.request_id == id)
        {
            return Err(ErrorCode::RequestIdConflict);
        }
        match self
            .remote_workspace
            .approval_receipts
            .iter()
            .find(|r| r.binding.device_id == device && r.binding.request_id == id)
        {
            Some(r) if r.binding.fingerprint == fingerprint => {
                Ok(Some((r.binding.state, r.result(), r.binding.code)))
            }
            Some(_) => Err(ErrorCode::RequestIdConflict),
            None if self.remote_workspace.approval_receipts.len() >= 128 => {
                Err(ErrorCode::ResourceLimit)
            }
            None => Ok(None),
        }
    }
    fn reject_steer_identity(
        &self,
        device: &str,
        request: &str,
    ) -> Result<(), crate::remote::protocol::ErrorCode> {
        if self
            .remote_workspace
            .steer_receipts
            .iter()
            .any(|r| r.device_id == device && r.request_id == request)
        {
            return Err(crate::remote::protocol::ErrorCode::RequestIdConflict);
        }
        Ok(())
    }
    pub(crate) fn steer_receipt(
        &self,
        device: &str,
        id: &str,
        fingerprint: &str,
    ) -> Result<
        Option<(
            crate::remote::protocol::ExecutionState,
            serde_json::Value,
            Option<crate::remote::protocol::ErrorCode>,
        )>,
        crate::remote::protocol::ErrorCode,
    > {
        use crate::remote::protocol::ErrorCode;
        self.reject_prompt_identity(device, id)?;
        if self
            .remote_workspace
            .receipts
            .iter()
            .any(|r| r.device_id == device && r.request_id == id)
            || self
                .remote_workspace
                .cancel_receipts
                .iter()
                .any(|r| r.device_id == device && r.request_id == id)
            || self
                .remote_workspace
                .approval_receipts
                .iter()
                .any(|r| r.binding.device_id == device && r.binding.request_id == id)
        {
            return Err(ErrorCode::RequestIdConflict);
        }
        match self
            .remote_workspace
            .steer_receipts
            .iter()
            .find(|r| r.device_id == device && r.request_id == id)
        {
            Some(r) if r.fingerprint == fingerprint => Ok(Some((r.state, r.result(), r.code))),
            Some(_) => Err(ErrorCode::RequestIdConflict),
            None if self.remote_workspace.steer_receipts.len() >= 128 => {
                Err(ErrorCode::ResourceLimit)
            }
            None => Ok(None),
        }
    }
    pub(crate) fn commit_steer_receipt(
        &mut self,
        device: &str,
        request: &crate::remote::protocol::Envelope,
        fingerprint: &str,
        target: &str,
        state: crate::remote::protocol::ExecutionState,
        code: Option<crate::remote::protocol::ErrorCode>,
    ) -> Result<(), String> {
        let receipt = CancelReceipt {
            device_id: device.into(),
            request_id: request.id.clone().ok_or("missing steering ID")?,
            fingerprint: fingerprint.into(),
            project_id: request.project_id.clone().ok_or("missing project")?,
            session_id: request.session_id.clone().ok_or("missing session")?,
            target_request_id: target.into(),
            state,
            code,
        };
        if !receipt.valid() {
            return Err("invalid steering receipt".into());
        }
        let mut remote = self.remote_workspace.clone();
        if let Some(old) = remote
            .steer_receipts
            .iter_mut()
            .find(|r| r.device_id == device && r.request_id == receipt.request_id)
        {
            if old.fingerprint != fingerprint
                || old.state != crate::remote::protocol::ExecutionState::UnknownOutcome
            {
                return Err("steering receipt conflict".into());
            }
            *old = receipt;
        } else {
            self.steer_receipt(device, &receipt.request_id, fingerprint)
                .map_err(|_| "steering identity conflict or capacity")?;
            remote.steer_receipts.push(receipt);
        }
        let bytes = self.core_bytes()?;
        self.checkpoint
            .as_mut()
            .ok_or("steering requires durable checkpoint")?
            .commit(&bytes, Some(&remote.to_bytes()?))?;
        self.remote_workspace = remote;
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_approval_receipt(
        &mut self,
        device: &str,
        request: &crate::remote::protocol::Envelope,
        fingerprint: &str,
        target: &str,
        digest: &str,
        decision: crate::approval::ApprovalDecision,
        state: crate::remote::protocol::ExecutionState,
        code: Option<crate::remote::protocol::ErrorCode>,
    ) -> Result<(), String> {
        let receipt = ApprovalReceipt {
            binding: CancelReceipt {
                device_id: device.into(),
                request_id: request.id.clone().ok_or("missing request ID")?,
                fingerprint: fingerprint.into(),
                project_id: request.project_id.clone().ok_or("missing project")?,
                session_id: request.session_id.clone().ok_or("missing session")?,
                target_request_id: target.into(),
                state,
                code,
            },
            digest: digest.into(),
            decision,
        };
        if !receipt.valid() {
            return Err("invalid approval receipt".into());
        }
        let mut remote = self.remote_workspace.clone();
        if let Some(old) = remote.approval_receipts.iter_mut().find(|r| {
            r.binding.device_id == device && r.binding.request_id == receipt.binding.request_id
        }) {
            if old.binding.fingerprint != fingerprint
                || old.binding.state != crate::remote::protocol::ExecutionState::UnknownOutcome
            {
                return Err("approval receipt conflict".into());
            }
            *old = receipt;
        } else {
            self.approval_receipt(device, &receipt.binding.request_id, fingerprint)
                .map_err(|_| "approval receipt conflict or capacity")?;
            remote.approval_receipts.push(receipt);
        }
        let bytes = self.core_bytes()?;
        self.checkpoint
            .as_mut()
            .ok_or("approval requires durable checkpoint")?
            .commit(&bytes, Some(&remote.to_bytes()?))?;
        self.remote_workspace = remote;
        Ok(())
    }
    pub(crate) fn commit_cancel_receipt(
        &mut self,
        device: &str,
        request: &crate::remote::protocol::Envelope,
        fingerprint: &str,
        target: &str,
        state: crate::remote::protocol::ExecutionState,
        code: Option<crate::remote::protocol::ErrorCode>,
    ) -> Result<(), String> {
        let receipt = CancelReceipt {
            device_id: device.into(),
            request_id: request.id.clone().ok_or("missing request ID")?,
            fingerprint: fingerprint.into(),
            project_id: request.project_id.clone().ok_or("missing project ID")?,
            session_id: request.session_id.clone().ok_or("missing session ID")?,
            target_request_id: target.into(),
            state,
            code,
        };
        if !receipt.valid() {
            return Err("invalid cancellation receipt".into());
        }
        let mut remote = self.remote_workspace.clone();
        if let Some(previous) = remote
            .cancel_receipts
            .iter_mut()
            .find(|old| old.device_id == device && old.request_id == receipt.request_id)
        {
            if previous.fingerprint != fingerprint
                || previous.state != crate::remote::protocol::ExecutionState::UnknownOutcome
            {
                return Err("cancellation receipt conflict".into());
            }
            *previous = receipt;
        } else {
            if remote.cancel_receipts.len() >= 128
                || remote
                    .receipts
                    .iter()
                    .any(|old| old.device_id == device && old.request_id == receipt.request_id)
            {
                return Err("cancellation receipt capacity or identity conflict".into());
            }
            remote.cancel_receipts.push(receipt);
        }
        let bytes = self.core_bytes()?;
        self.checkpoint
            .as_mut()
            .ok_or("cancellation requires durable checkpoint")?
            .commit(&bytes, Some(&remote.to_bytes()?))?;
        self.remote_workspace = remote;
        Ok(())
    }
    /// Commit the workspace and retry receipt in the same compare-and-replace checkpoint.
    pub(crate) fn publish_remote_workspace(
        &mut self,
        candidate: ProjectWorkspace,
        device: &str,
        request: &str,
        fingerprint: &str,
    ) -> Result<serde_json::Value, String> {
        if !self.has_workspace_checkpoint() || self.pending_remote_receipt.is_some() {
            return Err("remote workspace requires an available durable checkpoint".into());
        }
        let revision = self
            .revision
            .checked_add(1)
            .ok_or("workspace revision exhausted")?;
        let result = serde_json::json!({"workspace_revision": revision,
            "active_project_id": candidate.active().map(|tab| tab.id().as_str()),
            "required_owner": self.remote_owner});
        self.pending_remote_receipt = Some(WorkspaceReceipt {
            device_id: device.into(),
            request_id: request.into(),
            fingerprint: fingerprint.into(),
            result: result.clone(),
            worktree_intent: None,
            quota_intent: None,
        });
        let published = self.publish(candidate, &Default::default());
        self.pending_remote_receipt = None;
        published?;
        Ok(result)
    }
}
