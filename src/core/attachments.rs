//! Workspace attachment staging, `MediaBlobStore` disk-offload materialization, and stored content validation.

use std::path::Path;

use serde_json::Value;

use super::{Agent, AgentError, AgentPhase, ToolRuntime, Turn};
use crate::{
    approval::{ApprovalCoordinator, ApprovalPolicy},
    backend::BackendError,
    protocols::content,
    tools::{SideEffectPolicy, ToolContext, ToolRegistry},
};

impl Agent {
    pub fn set_attachment_workspace(&mut self, context: ToolContext) {
        if let Some(runtime) = self.tools.as_mut() {
            runtime.context = context;
        } else {
            self.tools = Some(ToolRuntime {
                registry: std::sync::Arc::new(ToolRegistry::new()),
                sequential: false,
                context,
                policy: SideEffectPolicy::read_only(),
                approval: ApprovalCoordinator::for_session(self.session.session_id()),
                approval_policy: ApprovalPolicy::default()
                    .with_remembered_events(self.session.events()),
                configured_approval_policy: ApprovalPolicy::default(),
                worker_binding: None,
                doom_loop_counts: std::collections::BTreeMap::new(),
            });
        }
    }

    /// Return the host-fixed workspace used to materialize path attachments.
    /// Hosts can use this to resolve slash-command paths against the same
    /// boundary as provider requests instead of assuming the process cwd.
    pub fn attachment_workspace_root(&self) -> Option<&Path> {
        self.tools
            .as_ref()
            .map(|runtime| runtime.context.workspace_root())
    }

    /// Stage one validated attachment for the next admitted turn.  The
    /// workspace bytes are read once now to prove that the path is valid and
    /// bounded, then read and hashed again at turn admission so the provider
    /// sees the current file rather than a stale snapshot.  Bytes are never
    /// retained in the journal by this operation.
    pub fn stage_attachment(
        &mut self,
        attachment: crate::backend::InputAttachment,
    ) -> Result<(), AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        attachment.validate()?;
        if self.pending_attachments.len() >= crate::backend::MAX_ATTACHMENTS_PER_TURN {
            return Err(AgentError::InvalidTurn(format!(
                "pending attachments exceed {}",
                crate::backend::MAX_ATTACHMENTS_PER_TURN
            )));
        }
        // A path attachment must be checked against the host-fixed tool
        // workspace now. URL/provider-file references do not need local I/O.
        if attachment.path.is_some() {
            let _ = self
                .materialize_attachments("pending-attachment", std::slice::from_ref(&attachment))?;
        }
        self.pending_attachments.push(attachment);
        Ok(())
    }

    /// Return references waiting to be consumed by the next turn.  The slice
    /// contains no file bytes and is safe for bounded status projections.
    pub fn pending_attachments(&self) -> &[crate::backend::InputAttachment] {
        &self.pending_attachments
    }

    /// Drop staged references explicitly, for example when a host switches to
    /// another session or the user cancels an attachment workflow.
    pub fn clear_pending_attachments(&mut self) {
        self.pending_attachments.clear();
        self.pending_attachments.shrink_to(0);
    }

    pub(super) fn materialize_attachments(
        &self,
        input_turn_id: &str,
        attachments: &[crate::backend::InputAttachment],
    ) -> Result<Vec<crate::backend::RequestAttachment>, AgentError> {
        if let Some(capabilities) = self.backend.model_capabilities(self.model.as_deref())?
            && attachments.iter().any(|attachment| match attachment.kind {
                crate::backend::AttachmentKind::Image => !capabilities.images,
                crate::backend::AttachmentKind::File => !capabilities.files,
            })
        {
            return Err(AgentError::InvalidTurn(
                "selected model or wire does not support attachment kind".into(),
            ));
        }
        use crate::backend::{
            INLINE_MEDIA_THRESHOLD_BYTES, MAX_ATTACHMENT_BYTES, MAX_SESSION_MEDIA_RAM_BYTES,
            MAX_TOTAL_ATTACHMENT_BYTES, MediaBlobStore, RequestAttachment,
        };
        use sha2::{Digest, Sha256};
        use std::io::Read;

        let mut total = 0_usize;
        let mut inline_ram_bytes = 0_usize;
        let mut materialized = Vec::with_capacity(attachments.len());
        for input in attachments {
            input.validate()?;
            if let Some(path) = &input.path {
                let (filename, mut file, meta_len) = if Path::new(path).is_absolute() {
                    open_host_staged_attachment(
                        path,
                        &self.host_overrides.attachment_roots,
                        MAX_ATTACHMENT_BYTES,
                    )?
                } else {
                    let runtime = self.tools.as_ref().ok_or_else(|| {
                        AgentError::InvalidTurn(
                            "workspace attachments require a configured tool workspace".into(),
                        )
                    })?;
                    let (relative, file, meta_len) = runtime
                        .context
                        .open_attachment(path, MAX_ATTACHMENT_BYTES)?;
                    let fname = relative
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned);
                    (fname, file, meta_len)
                };
                let approx_size = usize::try_from(meta_len).unwrap_or(usize::MAX);
                if total.saturating_add(approx_size) > MAX_TOTAL_ATTACHMENT_BYTES {
                    return Err(AgentError::InvalidTurn(format!(
                        "attachments exceed {MAX_TOTAL_ATTACHMENT_BYTES} total bytes"
                    )));
                }
                let should_spill = approx_size > INLINE_MEDIA_THRESHOLD_BYTES
                    || inline_ram_bytes.saturating_add(approx_size) > MAX_SESSION_MEDIA_RAM_BYTES;
                if should_spill {
                    let remaining_budget = MAX_TOTAL_ATTACHMENT_BYTES.saturating_sub(total);
                    let cap = MAX_ATTACHMENT_BYTES.min(remaining_budget);
                    let blob = MediaBlobStore::default_store()
                        .put_reader(&mut file, cap as u64, Some(input.mime_type.as_str()))
                        .map_err(|error| {
                            if error.kind() == std::io::ErrorKind::InvalidData {
                                AgentError::Tool(crate::tools::ToolError::LimitExceeded(format!(
                                    "attachment exceeds {cap} bytes"
                                )))
                            } else {
                                AgentError::InvalidTurn(format!(
                                    "failed to spill attachment to blob store: {error}"
                                ))
                            }
                        })?;
                    let actual_size = usize::try_from(blob.size_bytes).unwrap_or(usize::MAX);
                    total = total.saturating_add(actual_size);
                    if total > MAX_TOTAL_ATTACHMENT_BYTES {
                        return Err(AgentError::InvalidTurn(format!(
                            "attachments exceed {MAX_TOTAL_ATTACHMENT_BYTES} total bytes"
                        )));
                    }
                    materialized.push(RequestAttachment::spilled(
                        input_turn_id,
                        input.clone(),
                        filename,
                        blob.sha256,
                        blob.size_bytes,
                    ));
                } else {
                    let mut bytes =
                        Vec::with_capacity(approx_size.min(INLINE_MEDIA_THRESHOLD_BYTES));
                    file.take(MAX_ATTACHMENT_BYTES.saturating_add(1) as u64)
                        .read_to_end(&mut bytes)
                        .map_err(|error| AgentError::Tool(crate::tools::ToolError::Io(error)))?;
                    if bytes.len() > MAX_ATTACHMENT_BYTES {
                        return Err(AgentError::Tool(crate::tools::ToolError::LimitExceeded(
                            format!("attachment exceeds {MAX_ATTACHMENT_BYTES} bytes"),
                        )));
                    }
                    let size = bytes.len();
                    total = total.saturating_add(size);
                    if total > MAX_TOTAL_ATTACHMENT_BYTES {
                        return Err(AgentError::InvalidTurn(format!(
                            "attachments exceed {MAX_TOTAL_ATTACHMENT_BYTES} total bytes"
                        )));
                    }
                    if size > INLINE_MEDIA_THRESHOLD_BYTES
                        || inline_ram_bytes.saturating_add(size) > MAX_SESSION_MEDIA_RAM_BYTES
                    {
                        let blob = MediaBlobStore::default_store()
                            .put_bytes(&bytes, Some(input.mime_type.as_str()))
                            .map_err(|error| {
                                AgentError::InvalidTurn(format!(
                                    "failed to spill attachment to blob store: {error}"
                                ))
                            })?;
                        drop(bytes);
                        materialized.push(RequestAttachment::spilled(
                            input_turn_id,
                            input.clone(),
                            filename,
                            blob.sha256,
                            blob.size_bytes,
                        ));
                    } else {
                        inline_ram_bytes = inline_ram_bytes.saturating_add(size);
                        let digest = format!("{:x}", Sha256::digest(&bytes));
                        materialized.push(RequestAttachment {
                            turn_id: input_turn_id.to_owned(),
                            input: input.clone(),
                            filename,
                            data: Some(bytes),
                            size_bytes: Some(u64::try_from(size).unwrap_or(u64::MAX)),
                            sha256: Some(digest),
                        });
                    }
                }
            } else if let Some(url) = &input.url
                && let Some(sha) = url.strip_prefix("blob://sha256/")
            {
                let store = MediaBlobStore::default_store();
                let blob_path = store.blob_path(sha).map_err(|e| {
                    AgentError::InvalidTurn(format!("invalid blob_sha256 `{sha}`: {e}"))
                })?;
                let meta = std::fs::metadata(&blob_path).map_err(|e| {
                    AgentError::InvalidTurn(format!("blob_sha256 `{sha}` not found: {e}"))
                })?;
                let size = usize::try_from(meta.len()).unwrap_or(usize::MAX);
                if size > MAX_ATTACHMENT_BYTES {
                    return Err(AgentError::Tool(crate::tools::ToolError::LimitExceeded(
                        format!("blob exceeds {MAX_ATTACHMENT_BYTES} bytes"),
                    )));
                }
                total = total.saturating_add(size);
                if total > MAX_TOTAL_ATTACHMENT_BYTES {
                    return Err(AgentError::InvalidTurn(format!(
                        "attachments exceed {MAX_TOTAL_ATTACHMENT_BYTES} total bytes"
                    )));
                }
                materialized.push(RequestAttachment::spilled(
                    input_turn_id,
                    input.clone(),
                    None,
                    sha.to_owned(),
                    meta.len(),
                ));
            } else if let Some(url) = &input.url
                && let Some((_, b64)) = url
                    .strip_prefix("data:")
                    .and_then(|s| s.split_once(";base64,"))
            {
                use base64::Engine as _;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .map_err(|e| {
                        AgentError::InvalidTurn(format!("invalid base64 attachment: {e}"))
                    })?;
                if bytes.len() > MAX_ATTACHMENT_BYTES {
                    return Err(AgentError::Tool(crate::tools::ToolError::LimitExceeded(
                        format!("attachment exceeds {MAX_ATTACHMENT_BYTES} bytes"),
                    )));
                }
                let size = bytes.len();
                total = total.saturating_add(size);
                if total > MAX_TOTAL_ATTACHMENT_BYTES {
                    return Err(AgentError::InvalidTurn(format!(
                        "attachments exceed {MAX_TOTAL_ATTACHMENT_BYTES} total bytes"
                    )));
                }
                let mut sanitized_input = input.clone();
                if size > INLINE_MEDIA_THRESHOLD_BYTES
                    || inline_ram_bytes.saturating_add(size) > MAX_SESSION_MEDIA_RAM_BYTES
                {
                    let blob = MediaBlobStore::default_store()
                        .put_bytes(&bytes, Some(input.mime_type.as_str()))
                        .map_err(|error| {
                            AgentError::InvalidTurn(format!(
                                "failed to spill inline attachment to blob store: {error}"
                            ))
                        })?;
                    sanitized_input.url = Some(format!("blob://sha256/{}", blob.sha256));
                    materialized.push(RequestAttachment::spilled(
                        input_turn_id,
                        sanitized_input,
                        None,
                        blob.sha256,
                        blob.size_bytes,
                    ));
                } else {
                    inline_ram_bytes = inline_ram_bytes.saturating_add(size);
                    let digest = format!("{:x}", Sha256::digest(&bytes));
                    sanitized_input.url = None;
                    materialized.push(RequestAttachment {
                        turn_id: input_turn_id.to_owned(),
                        input: sanitized_input,
                        filename: None,
                        data: Some(bytes),
                        size_bytes: Some(u64::try_from(size).unwrap_or(u64::MAX)),
                        sha256: Some(digest),
                    });
                }
            } else {
                materialized.push(RequestAttachment {
                    turn_id: input_turn_id.to_owned(),
                    input: input.clone(),
                    filename: None,
                    data: None,
                    size_bytes: None,
                    sha256: None,
                });
            }
        }
        Ok(materialized)
    }

    /// The identity a provider file reference is bound to: provider, credential
    /// and route scope. A backend without an explicit connection still has a
    /// stable binding of its own, so its files are scoped rather than unbound,
    /// and a user cannot self-certify a scope through input.
    fn media_scope(&self) -> Result<content::MediaScope, BackendError> {
        let connection = self.backend.connection_snapshot(self.model.as_deref())?;
        let identity_scope = match &connection {
            Some(snapshot) if !snapshot.identity_scope.is_empty() => {
                snapshot.identity_scope.clone()
            }
            _ => {
                self.backend
                    .request_binding(self.model.as_deref())?
                    .identity_scope
            }
        };
        Ok(content::MediaScope {
            provider: connection
                .as_ref()
                .map(|snapshot| snapshot.provider.clone())
                .filter(|provider| !provider.is_empty())
                .unwrap_or_else(|| self.backend.name().to_owned()),
            credential_id: connection
                .as_ref()
                .and_then(|snapshot| snapshot.credential_ref.clone())
                .unwrap_or_default(),
            identity_scope,
        })
    }

    /// The ordered content recorded for one user turn: the turn text, then the
    /// attachments in exactly the order they were admitted. Only references and
    /// verified hashes are recorded; bytes, tokens and signed URLs never are.
    pub(super) fn turn_content_metadata(
        &self,
        turn: &Turn,
        attachments: &[crate::backend::RequestAttachment],
    ) -> Result<Option<Value>, BackendError> {
        content::stored_content_metadata(&turn.content, attachments, &self.media_scope()?)
    }

    /// Ordered content is authority, so a session is only adopted while every
    /// turn that records it still validates and still belongs to this
    /// connection. A turn written before the field existed records nothing and
    /// keeps its legacy text-only behaviour.
    pub(super) fn validate_stored_turn_content(&self, turns: &[Turn]) -> Result<(), AgentError> {
        let mut recorded = Vec::new();
        for turn in turns {
            let Some(metadata) = turn.metadata.as_ref() else {
                continue;
            };
            if let Some(stored) = content::parse_stored_content(metadata)? {
                recorded.push(stored);
            }
        }
        if recorded.is_empty() {
            // Nothing here asserts ordered content, so no connection state is
            // consulted and a legacy journal resumes exactly as it always did.
            return Ok(());
        }
        let current = self.media_scope()?;
        for stored in &recorded {
            content::validate_stored_content_scope(stored, &current)?;
        }
        Ok(())
    }

    /// Drop per-turn attachment and resource staging buffers and release their
    /// heap capacity back to zero so idle RSS stays compact.
    pub(super) fn release_turn_staging_buffers(&mut self) {
        self.active_attachments.clear();
        self.active_attachments.shrink_to(0);
        self.active_resources = None;
        self.active_resource_inputs.clear();
    }
}

/// Open an absolute host-staged attachment strictly inside one of the
/// host-authorized `attachment_roots` directories (`O_NOFOLLOW`, regular file,
/// `<= max_bytes`). Rejects any path outside configured roots fail-closed.
fn open_host_staged_attachment(
    raw_path: &str,
    attachment_roots: &[std::path::PathBuf],
    max_bytes: usize,
) -> Result<(Option<String>, std::fs::File, u64), AgentError> {
    if attachment_roots.is_empty() {
        return Err(AgentError::Tool(crate::tools::ToolError::PathDenied(
            "absolute attachment path denied: no host attachment_roots configured".into(),
        )));
    }
    let path = Path::new(raw_path);
    let sym_meta = std::fs::symlink_metadata(path)
        .map_err(|_| AgentError::Tool(crate::tools::ToolError::PathDenied(raw_path.into())))?;
    if sym_meta.file_type().is_symlink() || !sym_meta.is_file() {
        return Err(AgentError::Tool(crate::tools::ToolError::PathDenied(
            "host staged attachment must be a regular non-symlink file".into(),
        )));
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| AgentError::Tool(crate::tools::ToolError::PathDenied(raw_path.into())))?;
    if !attachment_roots
        .iter()
        .any(|root| canonical.starts_with(root))
    {
        return Err(AgentError::Tool(crate::tools::ToolError::PathDenied(
            "absolute attachment path is outside host-authorized attachment_roots".into(),
        )));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(&canonical)
        .map_err(|e| AgentError::Tool(crate::tools::ToolError::Io(e)))?;
    let meta = file
        .metadata()
        .map_err(|e| AgentError::Tool(crate::tools::ToolError::Io(e)))?;
    if !meta.is_file() {
        return Err(AgentError::Tool(crate::tools::ToolError::PathDenied(
            "host staged attachment is not a regular file".into(),
        )));
    }
    if meta.len() > max_bytes as u64 {
        return Err(AgentError::Tool(crate::tools::ToolError::LimitExceeded(
            format!("attachment exceeds {max_bytes} bytes"),
        )));
    }
    let filename = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned);
    Ok((filename, file, meta.len()))
}

pub(super) fn attachment_journal_metadata(
    attachments: &[crate::backend::RequestAttachment],
) -> Vec<Value> {
    attachments
        .iter()
        .map(|attachment| {
            let safe_url = attachment
                .input
                .url
                .as_deref()
                .filter(|u| !u.starts_with("data:"));
            serde_json::json!({
                "kind": attachment.input.kind,
                "mime_type": attachment.input.mime_type,
                "path": attachment.input.path,
                "url": safe_url,
                "file_id": attachment.input.file_id,
                "size_bytes": attachment.size_bytes,
                "sha256": attachment.sha256,
            })
        })
        .collect()
}

#[cfg(test)]
mod attachment_spill_tests {
    use super::*;
    use crate::{
        backend::{AttachmentKind, INLINE_MEDIA_THRESHOLD_BYTES, InputAttachment, MediaBlobStore},
        session::SessionStore,
    };

    #[test]
    fn small_attachment_stays_inline_and_large_attachment_spills_to_blob_store() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("small.txt"), b"hello small").unwrap();
        let large_bytes = vec![b'A'; INLINE_MEDIA_THRESHOLD_BYTES + 1024];
        std::fs::write(root.join("large.bin"), &large_bytes).unwrap();

        let session = SessionStore::open_in_workspace(root.join("s.jsonl"), root).unwrap();
        let mut agent = Agent::with_echo(session);
        agent.set_attachment_workspace(ToolContext::new(root).unwrap());

        let inputs = vec![
            InputAttachment {
                kind: AttachmentKind::File,
                mime_type: "text/plain".into(),
                path: Some("small.txt".into()),
                url: None,
                file_id: None,
            },
            InputAttachment {
                kind: AttachmentKind::File,
                mime_type: "application/octet-stream".into(),
                path: Some("large.bin".into()),
                url: None,
                file_id: None,
            },
        ];
        let materialized = agent
            .materialize_attachments("turn-spill", &inputs)
            .unwrap();
        assert_eq!(materialized.len(), 2);
        assert_eq!(
            materialized[0].data.as_deref(),
            Some(b"hello small".as_slice())
        );
        assert!(!materialized[0].is_spilled_blob());

        assert!(materialized[1].data.is_none());
        assert!(materialized[1].is_spilled_blob());
        let sha = materialized[1].sha256.as_deref().unwrap();
        let store = MediaBlobStore::default_store();
        let stored = store
            .read_blob_bounded(sha, large_bytes.len().saturating_add(64))
            .unwrap();
        assert_eq!(stored, large_bytes);
        if let Ok(path) = store.blob_path(sha) {
            let _ = std::fs::remove_file(path);
        }

        agent.active_attachments = materialized;
        agent.release_turn_staging_buffers();
        assert!(agent.active_attachments.is_empty());
        assert_eq!(agent.active_attachments.capacity(), 0);
    }
}
