//! ZPO-006 integration & fault-injection suite:
//! - Fail-closed L1/L2 `EffectiveProfile` preservation across SSH disconnect/reconnect
//! - `OC-002` `tools_policy` deny-stickiness & `env_refs` non-widening across reconnect
//! - Secret-free recovery snapshot serialization (ZERO plaintext secrets, `KEY=VAL`,
//!   or `LD_*`/`DYLD_*`/`PATH`/`HOME`/`SSH_*`/`GIT_SSH*`)
//! - Remote `ssh://` `/btw <question>` LF-JSONL framing (`RemoteBtwRequest` /
//!   `RemoteBtwCancel`), ZERO local `mmap` attempts, and instant cancel propagation

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tempfile::TempDir;
use zenpi::ssh::known_hosts::record_tofu_entry;
use zenpi::ssh::recovery::{
    RecoveryError, RecoveryExecutor, SceneRestorer, WorkspaceRestore, clamp_recovered_profile,
    reconcile_recovered_profile, serialize_recovery_snapshot_safe,
    validate_recovery_snapshot_secret_free,
};
use zenpi::ssh::transport::{
    CommandRequest, CommandResponse, PresentedHostKey, RemoteBtwCancel, RemoteBtwRequest,
    RemoteSessionTarget, SshInvocationOptions, SshRunner, SshTransport, build_remote_btw_dispatch,
};
use zenpi::ssh::{SshConfig, parse_ssh_config};
use zenpi::synergy::bento::{BentoLayoutSpec, PresetKind};
use zenpi::synergy::btw_contract::{BtwEvent, BtwExecutionTier, BtwRequest, BtwStatus};
use zenpi::synergy::profile::{
    ApprovalLevel, EffectiveProfile, EnvRefAllowlist, GlobalProfileDefaults, MemoryTier,
    PageProfileOverride, ProjectTabProfile, ToolsPolicy, validate_env_ref_key,
};
use zenpi::synergy::tokens::AccentToken;
use zenpi::synergy::{
    ConnectionPhase, RemoteSessionError, RemoteSessionPort, SYNERGY_SCHEMA_VERSION,
    SessionRecoverySnapshot,
};

fn sample_key(seed: u8) -> PresentedHostKey {
    PresentedHostKey {
        key_type: "ssh-ed25519".to_owned(),
        key_blob: vec![seed; 32],
    }
}

fn readonly_profile() -> EffectiveProfile {
    let global = GlobalProfileDefaults {
        provider_profile: Some("codex".into()),
        model: Some("gpt-5.4".into()),
        reasoning_effort: Some("xhigh".into()),
        approval_mode: ApprovalLevel::WorkspaceWrite,
        tools_policy: ToolsPolicy {
            allowed_tools: Some(BTreeSet::from([
                "read_file".into(),
                "grep".into(),
                "write_file".into(),
            ])),
            denied_tools: BTreeSet::from(["rm_rf".into()]),
        },
        accent: AccentToken::Cobalt,
        default_memory_tier: MemoryTier::LazyHibernate,
    };
    let tab = ProjectTabProfile {
        approval_mode: Some(ApprovalLevel::ReadOnly),
        tools_policy: Some(ToolsPolicy {
            allowed_tools: Some(BTreeSet::from(["read_file".into(), "grep".into()])),
            denied_tools: BTreeSet::from(["shell".into()]),
        }),
        env_refs: EnvRefAllowlist::from_keys(["OPENAI_API_KEY", "ZENPI_AUTH_SLOT"]).unwrap(),
        accent: Some(AccentToken::Sage),
        ..ProjectTabProfile::default()
    };
    EffectiveProfile::resolve(&global, Some(&tab), None, false).unwrap()
}

fn make_snapshot(profile: Option<EffectiveProfile>) -> SessionRecoverySnapshot {
    SessionRecoverySnapshot {
        schema_version: SYNERGY_SCHEMA_VERSION,
        workspace_id: "ws-remote-prod".into(),
        page_id: "pg-audit".into(),
        host_id: Some("gpu-01".into()),
        cwd: "/srv/zenpi/repo".into(),
        layout: BentoLayoutSpec::preset_default(PresetKind::Project),
        pty_ids: vec!["pty-1".into()],
        headless_sequences: BTreeMap::from([("agent-main".into(), 17)]),
        scrollback_tail: BTreeMap::from([("pty-1".into(), "ready\n".into())]),
        effective_profile: profile,
        updated_ms: 1_735_000_000_000,
    }
}

#[derive(Default)]
struct RecordingExecutor {
    restored: Vec<WorkspaceRestore>,
}

impl RecoveryExecutor for RecordingExecutor {
    fn restore_workspace(&mut self, workspace: &WorkspaceRestore) -> Result<(), String> {
        self.restored.push(workspace.clone());
        Ok(())
    }
    fn reattach_pty(&mut self, _pty_id: &str, _replay_tail: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn spawn_pty(&mut self, _pty_id: &str, _cwd: &str, _replay_tail: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn send_headless_resume(&mut self, _agent_id: &str, _command_json: &str) -> Result<(), String> {
        Ok(())
    }
}

struct MockBtwRunner {
    key: PresentedHostKey,
    recorded_requests: Vec<CommandRequest>,
    cancel_on_first_btw: Option<Arc<AtomicBool>>,
    reply_stdout: Vec<u8>,
}

impl MockBtwRunner {
    fn new(key: PresentedHostKey, reply_stdout: Vec<u8>) -> Self {
        Self {
            key,
            recorded_requests: Vec::new(),
            cancel_on_first_btw: None,
            reply_stdout,
        }
    }
}

impl SshRunner for MockBtwRunner {
    fn run(&mut self, request: &CommandRequest) -> Result<CommandResponse, RemoteSessionError> {
        self.recorded_requests.push(request.clone());
        let stdin_str = String::from_utf8_lossy(&request.stdin);
        if stdin_str.contains("\"type\":\"btw\"")
            && let Some(flag) = &self.cancel_on_first_btw
        {
            flag.store(true, Ordering::Release);
        }
        let stdout = if stdin_str.contains("\"type\":\"btw\"") {
            self.reply_stdout.clone()
        } else {
            Vec::new()
        };
        Ok(CommandResponse {
            exit_code: 0,
            stdout,
            stderr: Vec::new(),
        })
    }

    fn fetch_host_key(
        &mut self,
        _host: &zenpi::ssh::ResolvedHost,
    ) -> Result<PresentedHostKey, RemoteSessionError> {
        Ok(self.key.clone())
    }

    fn read_sftp_file(
        &mut self,
        _sftp_argv: &[String],
        _remote_path: &str,
        _max_bytes: usize,
    ) -> Result<Vec<u8>, RemoteSessionError> {
        Ok(Vec::new())
    }
}

fn connected_transport(dir: &TempDir, runner: MockBtwRunner) -> (SshTransport, PathBuf) {
    let kh = dir.path().join("known_hosts");
    record_tofu_entry(
        &kh,
        "gpu-01.example",
        22,
        &runner.key.key_type,
        &runner.key.key_blob,
    )
    .unwrap();
    let cfg: SshConfig =
        parse_ssh_config("Host gpu-01\n  HostName gpu-01.example\n  User deploy\n  Port 22\n")
            .unwrap();
    let mut transport = SshTransport::new(cfg, kh.clone(), Box::new(runner));
    assert_eq!(
        transport.connect("gpu-01").unwrap(),
        ConnectionPhase::Connected
    );
    (transport, kh)
}

#[test]
fn reconnect_preserves_readonly_profile_and_blocks_silent_escalation() {
    let pre = readonly_profile();
    assert_eq!(pre.approval_mode, ApprovalLevel::ReadOnly);

    let mut restorer = SceneRestorer::new();
    let mut exec = RecordingExecutor::default();
    let alive = BTreeSet::from(["pty-1".to_owned()]);

    // Initial restore pins the ReadOnly EffectiveProfile automatically.
    let initial_snap = make_snapshot(Some(pre.clone()));
    let plan0 = restorer.plan(&initial_snap, &alive).unwrap();
    assert_eq!(
        plan0
            .workspace
            .effective_profile
            .as_ref()
            .map(|p| p.approval_mode),
        Some(ApprovalLevel::ReadOnly)
    );
    let outcome = restorer.execute(&plan0, &mut exec);
    assert!(outcome.is_clean());
    assert_eq!(
        restorer.pinned_profile("ws-remote-prod", "pg-audit"),
        Some(&pre)
    );

    // 1. Reconnect omitting `effective_profile` MUST retain pinned ReadOnly (never drop to default/WorkspaceWrite).
    let omitted_snap = make_snapshot(None);
    let plan_omitted = restorer.plan(&omitted_snap, &alive).unwrap();
    let preserved = plan_omitted
        .workspace
        .effective_profile
        .expect("pinned profile must be preserved");
    assert_eq!(preserved.approval_mode, ApprovalLevel::ReadOnly);
    assert!(!preserved.tools_policy.is_tool_permitted("shell"));
    assert!(!preserved.tools_policy.is_tool_permitted("rm_rf"));

    // 2. Reconnect attempting silent escalation ReadOnly -> WorkspaceWrite or FullAccess MUST fail closed!
    for escalated_level in [ApprovalLevel::WorkspaceWrite, ApprovalLevel::FullAccess] {
        let mut escalated = pre.clone();
        escalated.approval_mode = escalated_level;
        let bad_snap = make_snapshot(Some(escalated.clone()));
        let err = restorer.plan(&bad_snap, &alive).unwrap_err();
        assert!(
            matches!(err, RecoveryError::ProfileViolation(_)),
            "expected ProfileViolation for {escalated_level:?}, got {err:?}"
        );

        // Strict clamping helper clamps back to ReadOnly without escalating.
        let clamped = clamp_recovered_profile(&pre, &escalated, false).unwrap();
        assert_eq!(clamped.approval_mode, ApprovalLevel::ReadOnly);
        assert!(clamped.approval_clamped);
        assert!(!clamped.explicit_confirm_used);
    }

    // 3. Explicit confirmation permits widening ApprovalLevel while keeping OC-002 deny-stickiness!
    let mut confirmed_cand = pre.clone();
    confirmed_cand.approval_mode = ApprovalLevel::WorkspaceWrite;
    confirmed_cand.tools_policy = ToolsPolicy {
        allowed_tools: Some(BTreeSet::from([
            "read_file".into(),
            "write_file".into(),
            "shell".into(), // tries to re-allow previously denied `shell`
        ])),
        denied_tools: BTreeSet::new(), // tries to clear denied_tools
    };
    let confirmed_snap = make_snapshot(Some(confirmed_cand));
    let plan_confirmed = restorer
        .plan_with_confirm(&confirmed_snap, &alive, true)
        .unwrap();
    let eff = plan_confirmed.workspace.effective_profile.unwrap();
    assert_eq!(eff.approval_mode, ApprovalLevel::WorkspaceWrite);
    assert!(eff.explicit_confirm_used);
    assert!(
        !eff.tools_policy.is_tool_permitted("shell"),
        "OC-002 deny-stickiness violated: previously denied `shell` re-enabled"
    );
    assert!(
        !eff.tools_policy.is_tool_permitted("rm_rf"),
        "OC-002 deny-stickiness violated: previously denied `rm_rf` re-enabled"
    );
    assert!(eff.tools_policy.is_tool_permitted("write_file"));
}

#[test]
fn tools_policy_deny_stickiness_and_env_refs_non_widening_across_transport_resume() {
    let dir = TempDir::new().unwrap();
    let key = sample_key(7);
    let (mut transport, _kh) = connected_transport(&dir, MockBtwRunner::new(key, Vec::new()));

    let pre = readonly_profile();
    let snap1 = make_snapshot(Some(pre.clone()));
    transport.resume_from_snapshot(&snap1).unwrap();

    // Candidate keeps ReadOnly but tries to inject a new env_ref and drop denied_tools.
    let mut cand = pre.clone();
    cand.tools_policy = ToolsPolicy {
        allowed_tools: Some(BTreeSet::from([
            "read_file".into(),
            "write_file".into(),
            "shell".into(),
        ])),
        denied_tools: BTreeSet::new(),
    };
    cand.env_refs = EnvRefAllowlist::from_keys(["OPENAI_API_KEY", "NEW_UNAPPROVED_SLOT"]).unwrap();

    let reconciled = reconcile_recovered_profile(&pre, Some(&cand), false).unwrap();
    assert_eq!(reconciled.approval_mode, ApprovalLevel::ReadOnly);
    assert!(reconciled.tools_policy.denied_tools.contains("shell"));
    assert!(reconciled.tools_policy.denied_tools.contains("rm_rf"));
    assert!(!reconciled.tools_policy.is_tool_permitted("write_file"));
    assert!(reconciled.tools_policy.is_tool_permitted("read_file"));
    assert!(reconciled.env_refs.contains("OPENAI_API_KEY"));
    assert!(!reconciled.env_refs.contains("NEW_UNAPPROVED_SLOT"));

    // Transport resume_from_snapshot refuses silent escalation on same workspace/page.
    let mut bad = pre.clone();
    bad.approval_mode = ApprovalLevel::FullAccess;
    let err = transport
        .resume_from_snapshot(&make_snapshot(Some(bad)))
        .unwrap_err();
    assert!(matches!(err, RemoteSessionError::InvalidRequest(_)));
    assert_eq!(
        transport
            .capture_recovery()
            .unwrap()
            .effective_profile
            .unwrap()
            .approval_mode,
        ApprovalLevel::ReadOnly
    );
}

#[test]
fn recovery_snapshot_serialization_rejects_secrets_and_forbidden_env_keys() {
    // 1. Clean allowlisted key-only env_refs serialize cleanly with zero secrets.
    let clean = make_snapshot(Some(readonly_profile()));
    let json = serialize_recovery_snapshot_safe(&clean).unwrap();
    assert!(json.contains("OPENAI_API_KEY"));
    assert!(json.contains("readOnly"));
    assert!(!json.contains("sk-"));
    assert!(!json.contains('='));

    // 2. Literal KEY=VAL and forbidden hijack keys are hard-rejected by EnvRefAllowlist & JSON deserialize.
    for bad_key in [
        "OPENAI_API_KEY=sk-live-secret",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
        "PATH",
        "HOME",
        "SSH_AUTH_SOCK",
        "SSH_ASKPASS",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
    ] {
        assert!(
            validate_env_ref_key(bad_key).is_err(),
            "expected rejection for forbidden env_ref `{bad_key}`"
        );
        let crafted = format!(
            r#"{{"schema_version":1,"approval_mode":"readOnly","accent":"cobalt","env_refs":["{bad_key}"],"memory_tier":"lazy_hibernate","layout_template":{{"kind":"freeform"}},"pin_prefix":false}}"#
        );
        assert!(
            serde_json::from_str::<EffectiveProfile>(&crafted).is_err(),
            "crafted EffectiveProfile with `{bad_key}` must fail deserialization"
        );
    }

    // 3. Plaintext secrets injected into snapshot metadata or scrollback are refused before serialization!
    let mut leaky = make_snapshot(Some(readonly_profile()));
    leaky.cwd = "/srv/repo/sk-proj-supersecretvalue1234567890".into();
    assert!(matches!(
        validate_recovery_snapshot_secret_free(&leaky),
        Err(RecoveryError::SecretLeakRefused(_))
    ));
    assert!(matches!(
        serialize_recovery_snapshot_safe(&leaky),
        Err(RecoveryError::SecretLeakRefused(_))
    ));

    let mut leaky_scroll = make_snapshot(Some(readonly_profile()));
    leaky_scroll.scrollback_tail.insert(
        "pty-1".into(),
        "Authorization: Bearer ghp_1234567890abcdef1234567890abcdef\n".into(),
    );
    assert!(matches!(
        serialize_recovery_snapshot_safe(&leaky_scroll),
        Err(RecoveryError::SecretLeakRefused(_))
    ));
}

#[test]
fn remote_ssh_btw_routes_strictly_over_lf_jsonl_with_zero_local_mmap_and_cancel_propagation() {
    let dir = TempDir::new().unwrap();
    let key = sample_key(9);

    // 1. RemoteBtwRequest strictly rejects local filesystem paths and non-ReadOnly approval.
    let ok_req = BtwRequest::new("btw-r1", "sess-remote-1", "Summarize failing test?");
    assert!(RemoteBtwRequest::new("/local/nonexistent/path", ok_req.clone()).is_err());

    let mut write_req = ok_req.clone();
    write_req.approval_level = ApprovalLevel::WorkspaceWrite;
    assert!(RemoteBtwRequest::new("ssh://deploy@gpu-01.example/srv/zenpi", write_req).is_err());

    // 2. Build dispatch plan on nonexistent ssh:// URI -> ZERO local mmap / fs access!
    let cfg = parse_ssh_config("Host gpu-01\n  HostName gpu-01.example\n  User deploy\n").unwrap();
    let resolved = cfg.resolve("gpu-01");
    let opts = SshInvocationOptions::default();
    let session = RemoteSessionTarget::NameOrId("sess-remote-1".into());
    let dispatch = build_remote_btw_dispatch(
        &resolved,
        &opts,
        &session,
        "ssh://deploy@gpu-01.example/nonexistent/remote/slab/path",
        ok_req.clone(),
        "zenpi",
    )
    .unwrap();
    assert_eq!(dispatch.tier, BtwExecutionTier::RemoteHeadlessJsonl);
    assert!(!dispatch.local_mmap_attempted);
    assert!(dispatch.request_jsonl.ends_with('\n'));
    assert_eq!(dispatch.request_jsonl.lines().count(), 1);
    let parsed_wire = RemoteBtwRequest::from_lf_jsonl(&dispatch.request_jsonl).unwrap();
    assert_eq!(parsed_wire.tier, BtwExecutionTier::RemoteHeadlessJsonl);
    assert_eq!(parsed_wire.request.request_id, "btw-r1");
    assert!(
        dispatch
            .argv
            .iter()
            .any(|a| a == "StrictHostKeyChecking=yes")
    );
    assert!(dispatch.argv.iter().any(|a| a == "ForwardAgent=no"));

    // 3. End-to-end SshTransport::dispatch_remote_btw receiving streaming LF-JSONL BtwEvent frames.
    let ev1 = serde_json::to_string(&BtwEvent::TextDelta {
        request_id: "btw-r1".into(),
        delta: "Two tests failed ".into(),
    })
    .unwrap();
    let ev2 = serde_json::to_string(&BtwEvent::Completed {
        request_id: "btw-r1".into(),
        answer: "Two tests failed in recovery.rs".into(),
    })
    .unwrap();
    let reply = format!("{ev1}\n{ev2}\n").into_bytes();
    let (mut transport, _kh) = connected_transport(&dir, MockBtwRunner::new(key.clone(), reply));
    let cancel_flag = AtomicBool::new(false);
    let receipt = transport
        .dispatch_remote_btw(
            "gpu-01",
            &session,
            "ssh://deploy@gpu-01.example/srv/zenpi",
            ok_req.clone(),
            "zenpi",
            &cancel_flag,
        )
        .unwrap();
    assert_eq!(receipt.status, BtwStatus::Completed);
    assert_eq!(receipt.metrics.tier, BtwExecutionTier::RemoteHeadlessJsonl);
    assert_eq!(receipt.answer, "Two tests failed in recovery.rs");
    assert!(!receipt.metrics.cancelled);

    // 4. Instant cancel propagation: flipping cancel flag emits LF-JSONL RemoteBtwCancel!
    let cancel_trigger = Arc::new(AtomicBool::new(false));
    let mut runner_cancel = MockBtwRunner::new(key, Vec::new());
    runner_cancel.cancel_on_first_btw = Some(Arc::clone(&cancel_trigger));
    let (mut transport2, _kh2) = connected_transport(&dir, runner_cancel);
    let cancel_receipt = transport2
        .dispatch_remote_btw(
            "gpu-01",
            &session,
            "ssh://deploy@gpu-01.example/srv/zenpi",
            BtwRequest::new("btw-r2", "sess-remote-1", "long query"),
            "zenpi",
            &cancel_trigger,
        )
        .unwrap();
    assert_eq!(cancel_receipt.status, BtwStatus::Cancelled);
    assert!(cancel_receipt.metrics.cancelled);
    assert_eq!(
        cancel_receipt.metrics.tier,
        BtwExecutionTier::RemoteHeadlessJsonl
    );

    // Explicit cancel_remote_btw produces valid single-line LF-JSONL cancel frame.
    let cancel_frame = RemoteBtwCancel::new("btw-r2", "sess-remote-1", Some("esc".into())).unwrap();
    let wire = transport2
        .cancel_remote_btw("gpu-01", &session, &cancel_frame, "zenpi")
        .unwrap();
    assert!(wire.ends_with('\n'));
    assert_eq!(RemoteBtwCancel::from_lf_jsonl(&wire).unwrap(), cancel_frame);

    // Confirm L2 PageProfileOverride resolution also pairs cleanly with RemoteBtwRequest.
    let mut page_req = BtwRequest::new("btw-r3", "sess-remote-1", "check profile");
    let eff = EffectiveProfile::resolve(
        &GlobalProfileDefaults::default(),
        None,
        Some(&PageProfileOverride {
            model: Some("flash".into()),
            ..PageProfileOverride::default()
        }),
        false,
    )
    .unwrap();
    page_req.effective_profile = Some(eff);
    let wire3 = RemoteBtwRequest::new("ssh://deploy@gpu-01.example/srv/zenpi", page_req)
        .unwrap()
        .to_lf_jsonl()
        .unwrap();
    assert!(wire3.contains("\"flash\""));
}
