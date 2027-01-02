//! ZPP-014 integration tests: L1 Tab & L2 Page layered profiles, `ProfileCascadeV1`
//! conformance against `../raisin/verify/conformance/slab_abi_v1.tsv` (`PROF-001..004`),
//! `EnvRefAllowlist` security hardening, 3-state `PageResidency`, and v5 checkpoint
//! backward compatibility.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Instant;

use tempfile::TempDir;
use zenpi::approval::ApprovalMode;
use zenpi::config::{ConfigFile, ProviderProfile};
use zenpi::project_workspace::ProjectWorkspace;
use zenpi::synergy::bento::{BentoLayoutSpec, PresetKind};
use zenpi::synergy::profile::{
    ApprovalLevel, EffectiveProfile, EnvRefAllowlist, GlobalProfileDefaults,
    HibernatablePageBuffers, MemoryTier, PageActivitySnapshot, PageLayoutTemplate,
    PageProfileOverride, PageResidency, PageResidencyEvent, ProfileError, ProjectTabProfile,
    TAB_PAGE_PROFILE_SCHEMA_VERSION, TabPageProfileSpec, ToolsPolicy, approval_rank,
    resolve_effective_approval, validate_env_ref_key,
};
use zenpi::synergy::tokens::AccentToken;
use zenpi::synergy::{SYNERGY_SCHEMA_VERSION, SessionRecoverySnapshot};
use zenpi::worktree::subtab::SubtabState;

#[test]
fn prof_vectors_match_shared_raisin_conformance_tsv() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let local_tsv = manifest_dir.join("verify/conformance/slab_abi_v1.tsv");
    let tsv_path = if local_tsv.is_file() {
        local_tsv
    } else {
        manifest_dir.join("../raisin/verify/conformance/slab_abi_v1.tsv")
    };
    let text = std::fs::read_to_string(&tsv_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", tsv_path.display()));

    let mut checked = 0_usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        if cols.len() < 4 || cols[1] != "profile_cascade_v1" {
            continue;
        }
        let vector_id = cols[0];
        let expected = ApprovalLevel::parse(cols[2])
            .unwrap_or_else(|| panic!("{vector_id}: invalid expected level {}", cols[2]));
        let parts: Vec<&str> = cols[3].split(',').collect();
        assert_eq!(parts.len(), 4, "{vector_id}: malformed payload {}", cols[3]);
        let global_lvl = ApprovalLevel::parse(parts[0]).expect("global approval level");
        let tab_ovr = if parts[1] == "none" {
            None
        } else {
            Some(ApprovalLevel::parse(parts[1]).expect("tab approval level"))
        };
        let page_ovr = if parts[2] == "none" {
            None
        } else {
            Some(ApprovalLevel::parse(parts[2]).expect("page approval level"))
        };
        let explicit_confirm: bool = parts[3].parse().expect("explicit_confirm bool");

        // Verify standalone pure function matching Lean `resolveEffectiveApproval`.
        assert_eq!(
            resolve_effective_approval(global_lvl, tab_ovr, page_ovr, explicit_confirm),
            expected,
            "{vector_id} mismatch on resolve_effective_approval"
        );

        // Verify full `EffectiveProfile::resolve` pipeline.
        let global = GlobalProfileDefaults {
            approval_mode: global_lvl,
            ..GlobalProfileDefaults::default()
        };
        let tab = tab_ovr.map(|lvl| ProjectTabProfile {
            approval_mode: Some(lvl),
            ..ProjectTabProfile::default()
        });
        let page = page_ovr.map(|lvl| PageProfileOverride {
            approval_mode: Some(lvl),
            ..PageProfileOverride::default()
        });
        let eff = EffectiveProfile::resolve(&global, tab.as_ref(), page.as_ref(), explicit_confirm)
            .unwrap_or_else(|e| panic!("{vector_id}: resolve failed: {e}"));
        assert_eq!(eff.approval_mode, expected, "{vector_id} mismatch");
        if !explicit_confirm {
            let tab_rank = approval_rank(tab_ovr.unwrap_or(global_lvl));
            assert!(
                approval_rank(eff.approval_mode) <= tab_rank,
                "{vector_id}: violated non-escalation invariant"
            );
        }
        checked += 1;
    }
    assert_eq!(
        checked, 4,
        "expected exactly 4 PROF-* vectors in slab_abi_v1.tsv"
    );
}

#[test]
fn env_ref_allowlist_hard_rejects_values_and_dangerous_keys() {
    // Allowed variable / auth-slot names only.
    let ok = EnvRefAllowlist::from_keys(["OPENAI_API_KEY", "ANTHROPIC_PROFILE", "ZENPI_SLOT_1"])
        .expect("safe env ref names must pass");
    assert_eq!(ok.len(), 3);
    assert!(ok.contains("OPENAI_API_KEY"));

    // Reject literal KEY=VALUE syntax (0 literal values in checkpoints!).
    for bad_val in ["OPENAI_API_KEY=sk-secret", "FOO=", "=BAR", "TOKEN=1234"] {
        assert!(
            matches!(
                validate_env_ref_key(bad_val),
                Err(ProfileError::EnvRefContainsValue(_))
            ),
            "expected EnvRefContainsValue for {bad_val}"
        );
    }

    // Hard-reject dangerous loader/shell/SSH keys regardless of case.
    for forbidden in [
        "LD_PRELOAD",
        "ld_library_path",
        "LD_AUDIT",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
        "PATH",
        "path",
        "HOME",
        "SSH_AUTH_SOCK",
        "SSH_ASKPASS",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
    ] {
        assert!(
            matches!(
                validate_env_ref_key(forbidden),
                Err(ProfileError::ForbiddenEnvRef(_))
            ),
            "expected ForbiddenEnvRef for {forbidden}"
        );
    }

    // Deserialization also enforces the guard (cannot bypass via crafted JSON).
    let crafted_json = r#"{"schema_version":1,"env_refs":["LD_PRELOAD"]}"#;
    let err = serde_json::from_str::<ProjectTabProfile>(crafted_json).unwrap_err();
    assert!(err.to_string().contains("forbidden"));

    let crafted_val_json = r#"{"schema_version":1,"env_refs":["API_KEY=sk-live"]}"#;
    let err = serde_json::from_str::<ProjectTabProfile>(crafted_val_json).unwrap_err();
    assert!(err.to_string().contains("literal value"));
}

#[test]
fn l2_layout_template_excludes_solo_and_dashboard_v182_f1() {
    assert_eq!(
        PageLayoutTemplate::parse_l2("freeform").unwrap(),
        PageLayoutTemplate::Freeform
    );
    assert_eq!(
        PageLayoutTemplate::parse_l2("review").unwrap(),
        PageLayoutTemplate::PresetTemplate(PresetKind::Review)
    );
    assert!(matches!(
        PageLayoutTemplate::parse_l2("solo"),
        Err(ProfileError::ForbiddenL2Layout(_))
    ));
    assert!(matches!(
        PageLayoutTemplate::parse_l2("dashboard"),
        Err(ProfileError::ForbiddenL2Layout(_))
    ));

    // Crafting a JSON PageProfileOverride with "solo" or "dashboard" must fail deserialization.
    for bad in [
        r#"{"layout_template":{"kind":"solo"}}"#,
        r#"{"layout_template":{"kind":"dashboard"}}"#,
    ] {
        assert!(serde_json::from_str::<PageProfileOverride>(bad).is_err());
    }
}

#[test]
fn tools_policy_cascade_preserves_oc002_deny_stickiness_and_config_l0_defaults() {
    let mut cfg = ConfigFile {
        default_profile: Some("work".into()),
        ..ConfigFile::default()
    };
    cfg.profiles.insert(
        "work".into(),
        ProviderProfile {
            model: Some("gpt-5.4".into()),
            model_reasoning_effort: Some("high".into()),
            ..ProviderProfile::default()
        },
    );
    let mut global = cfg.global_profile_defaults(None);
    global.approval_mode = ApprovalLevel::WorkspaceWrite;
    global.tools_policy = ToolsPolicy {
        allowed_tools: Some(BTreeSet::from([
            "read_file".into(),
            "edit_file".into(),
            "shell".into(),
        ])),
        denied_tools: BTreeSet::from(["rm_rf".into()]),
    };

    let tab = ProjectTabProfile {
        accent: Some(AccentToken::Sage),
        approval_mode: Some(ApprovalLevel::ReadOnly),
        tools_policy: Some(ToolsPolicy {
            allowed_tools: Some(BTreeSet::from(["read_file".into(), "edit_file".into()])),
            denied_tools: BTreeSet::from(["shell".into()]),
        }),
        env_refs: EnvRefAllowlist::from_keys(["OPENAI_API_KEY"]).unwrap(),
        default_memory_tier: Some(MemoryTier::LazyHibernate),
        ..ProjectTabProfile::default()
    };

    // Page attempts to escalate approval and re-enable `shell` without explicit_confirm.
    let page = PageProfileOverride {
        model: Some("claude-sonnet-4-6".into()),
        approval_mode: Some(ApprovalLevel::FullAccess),
        tools_policy: Some(ToolsPolicy {
            allowed_tools: Some(BTreeSet::from(["read_file".into(), "shell".into()])),
            denied_tools: BTreeSet::new(),
        }),
        layout_template: Some(PageLayoutTemplate::PresetTemplate(PresetKind::Review)),
        pin_prefix: Some(true),
        ..PageProfileOverride::default()
    };

    let spec = TabPageProfileSpec {
        schema_version: TAB_PAGE_PROFILE_SCHEMA_VERSION,
        global,
        tab: Some(tab.clone()),
        page: Some(page.clone()),
    };
    let eff = spec.resolve(false).unwrap();
    assert_eq!(eff.provider_profile.as_deref(), Some("work"));
    assert_eq!(eff.model.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(eff.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(eff.approval_mode, ApprovalLevel::ReadOnly);
    assert!(eff.approval_clamped);
    assert!(!eff.explicit_confirm_used);
    assert_eq!(eff.accent, AccentToken::Sage);
    assert!(eff.pin_prefix);
    assert_eq!(
        eff.layout_template,
        PageLayoutTemplate::PresetTemplate(PresetKind::Review)
    );
    assert!(eff.tools_policy.is_tool_permitted("read_file"));
    assert!(!eff.tools_policy.is_tool_permitted("shell"));
    assert!(!eff.tools_policy.is_tool_permitted("edit_file"));
    assert!(!eff.tools_policy.is_tool_permitted("rm_rf"));

    // zenterm MetaMap round-trip.
    let tab_meta = tab.to_zenterm_meta_value().unwrap();
    assert_eq!(
        ProjectTabProfile::from_zenterm_meta_value(&tab_meta).unwrap(),
        tab
    );
    let page_meta = page.to_zenterm_meta_value().unwrap();
    assert_eq!(
        PageProfileOverride::from_zenterm_meta_value(&page_meta).unwrap(),
        page
    );

    // ApprovalMode projection check.
    assert_eq!(
        ApprovalLevel::from_approval_mode(ApprovalMode::Never),
        ApprovalLevel::FullAccess
    );
    assert_eq!(
        ApprovalLevel::ReadOnly.to_approval_mode(),
        ApprovalMode::ReadOnly
    );
}

#[test]
fn three_state_page_residency_preserves_live_work_and_hibernates_cold_pages() {
    let mut page = HibernatablePageBuffers {
        residency: PageResidency::Active,
        rendered_markdown: (0..200)
            .map(|i| format!("rendered block {i}: {}", "x".repeat(256)))
            .collect(),
        transcript_lines: (0..200)
            .map(|i| format!("line {i}: {}", "y".repeat(128)))
            .collect(),
        active_stream_scratch: "streaming delta token...".into(),
        spine_entry_count: 32,
    };

    // 1. Blur while streaming -> BusyBackground (MUST NOT drop render caches or scratch!).
    let tr_busy_stream = page.apply(PageResidencyEvent::Blur(PageActivitySnapshot {
        phase_idle: false,
        is_streaming: true,
        pending_approvals: 0,
        pinned_btw: 0,
        memory_tier: MemoryTier::LazyHibernate,
    }));
    assert_eq!(tr_busy_stream.to, PageResidency::BusyBackground);
    assert!(!tr_busy_stream.drop_render_caches);
    assert!(tr_busy_stream.pause_ui_repaint);
    assert!(!page.rendered_markdown.is_empty());
    assert_eq!(page.active_stream_scratch, "streaming delta token...");

    // 2. Pending approval or pinned /btw also keeps page in BusyBackground.
    for busy_act in [
        PageActivitySnapshot {
            phase_idle: true,
            is_streaming: false,
            pending_approvals: 1,
            pinned_btw: 0,
            memory_tier: MemoryTier::LazyHibernate,
        },
        PageActivitySnapshot {
            phase_idle: true,
            is_streaming: false,
            pending_approvals: 0,
            pinned_btw: 1,
            memory_tier: MemoryTier::LazyHibernate,
        },
        PageActivitySnapshot {
            phase_idle: true,
            is_streaming: false,
            pending_approvals: 0,
            pinned_btw: 0,
            memory_tier: MemoryTier::Resident,
        },
    ] {
        let tr = page.apply(PageResidencyEvent::BackgroundQuiesced(busy_act));
        assert_eq!(tr.to, PageResidency::BusyBackground);
        assert!(!tr.drop_render_caches);
    }

    // 3. Once completely quiescent (idle, 0 approvals, 0 pinned /btw) -> Hibernated!
    page.active_stream_scratch.clear();
    page.active_stream_scratch.shrink_to(0);
    let tr_hib = page.apply(PageResidencyEvent::BackgroundQuiesced(
        PageActivitySnapshot {
            phase_idle: true,
            is_streaming: false,
            pending_approvals: 0,
            pinned_btw: 0,
            memory_tier: MemoryTier::LazyHibernate,
        },
    ));
    assert_eq!(tr_hib.to, PageResidency::Hibernated);
    assert!(tr_hib.drop_render_caches);
    assert!(tr_hib.keep_slab_spine);
    assert!(page.rendered_markdown.capacity() == 0);
    assert!(page.transcript_lines.capacity() == 0);
    // Retained dirty metadata <= 3 KiB per hibernated page (32 * 32B = 1024B).
    assert!(
        page.estimated_dirty_bytes() <= 3 * 1024,
        "hibernated page dirty bytes = {} > 3 KiB",
        page.estimated_dirty_bytes()
    );

    // 4. Wake < 2 ms back to Active.
    let t0 = Instant::now();
    let tr_wake = page.apply(PageResidencyEvent::Focus);
    let elapsed_us = t0.elapsed().as_micros();
    assert_eq!(tr_wake.to, PageResidency::Active);
    assert!(!tr_wake.pause_ui_repaint);
    assert!(elapsed_us < 2_000, "wake took {elapsed_us}us >= 2ms");
}

#[test]
fn v5_checkpoints_deserialize_cleanly_and_v6_sparse_overrides_roundtrip() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let canonical = repo.canonicalize().unwrap();

    // 1. ProjectWorkspace v5 JSON without `profile` field deserializes cleanly.
    let (ws, _) = ProjectWorkspace::default()
        .with_directory(Some(&canonical), &canonical)
        .unwrap();
    let v5_bytes = ws.to_json_bytes().unwrap();
    let v5_str = String::from_utf8(v5_bytes.clone()).unwrap();
    assert!(
        !v5_str.contains("profile"),
        "None sparse profile must omit key for v5 wire parity"
    );
    assert_eq!(ProjectWorkspace::from_json_bytes(&v5_bytes).unwrap(), ws);

    // Setting L1 Tab profile persists and validates on reload.
    let tab_id = ws.active().unwrap().id().clone();
    let tab_prof = ProjectTabProfile {
        accent: Some(AccentToken::Orchid),
        approval_mode: Some(ApprovalLevel::WorkspaceWrite),
        env_refs: EnvRefAllowlist::from_keys(["ANTHROPIC_API_KEY"]).unwrap(),
        ..ProjectTabProfile::default()
    };
    let ws_v6 = ws
        .with_tab_profile(&tab_id, Some(tab_prof.clone()))
        .unwrap();
    let reloaded = ProjectWorkspace::from_json_bytes(&ws_v6.to_json_bytes().unwrap()).unwrap();
    assert_eq!(reloaded.active().unwrap().profile(), Some(&tab_prof));

    // 2. HostSubtab / SubtabState v5 JSON without profile_override/residency deserializes cleanly.
    let subtabs = SubtabState::main(tab_id.as_str(), &canonical).unwrap();
    let subtab_v5_json = serde_json::to_string(&subtabs).unwrap();
    assert!(!subtab_v5_json.contains("profile_override"));
    assert!(!subtab_v5_json.contains("residency"));
    let parsed_v5: SubtabState = serde_json::from_str(&subtab_v5_json).unwrap();
    assert_eq!(parsed_v5, subtabs);

    let main_id = subtabs.active_id.clone();
    let page_ovr = PageProfileOverride {
        memory_tier: Some(MemoryTier::EphemeralBtw),
        pin_prefix: Some(true),
        ..PageProfileOverride::default()
    };
    let subtabs_v6 = subtabs
        .set_profile_override(&main_id, Some(page_ovr.clone()))
        .unwrap();
    let (subtabs_v6, tr) = subtabs_v6
        .transition_residency(
            &main_id,
            PageResidencyEvent::Blur(PageActivitySnapshot {
                phase_idle: true,
                is_streaming: false,
                pending_approvals: 0,
                pinned_btw: 0,
                memory_tier: MemoryTier::LazyHibernate,
            }),
        )
        .unwrap();
    assert_eq!(tr.to, PageResidency::Hibernated);
    subtabs_v6.validate(tab_id.as_str(), &canonical).unwrap();
    let subtabs_roundtrip: SubtabState =
        serde_json::from_slice(&serde_json::to_vec(&subtabs_v6).unwrap()).unwrap();
    assert_eq!(subtabs_roundtrip.tabs[0].profile_override, Some(page_ovr));
    assert_eq!(
        subtabs_roundtrip.tabs[0].residency,
        Some(PageResidency::Hibernated)
    );

    // 3. SessionRecoverySnapshot preserves EffectiveProfile across reconnect & accepts v5 JSON.
    let v5_recovery_json = serde_json::json!({
        "schema_version": SYNERGY_SCHEMA_VERSION,
        "workspace_id": "ws-1",
        "page_id": "pg-1",
        "host_id": "srv",
        "cwd": "/srv/repo",
        "layout": BentoLayoutSpec::preset_default(PresetKind::Project),
        "pty_ids": ["pty-1"],
        "headless_sequences": {},
        "scrollback_tail": {},
        "updated_ms": 1234
    });
    let parsed_recovery: SessionRecoverySnapshot =
        serde_json::from_value(v5_recovery_json).unwrap();
    parsed_recovery.validate().unwrap();
    assert!(parsed_recovery.effective_profile.is_none());

    let eff = EffectiveProfile::resolve(
        &GlobalProfileDefaults {
            approval_mode: ApprovalLevel::WorkspaceWrite,
            ..GlobalProfileDefaults::default()
        },
        Some(&tab_prof),
        None,
        false,
    )
    .unwrap();
    let mut v6_recovery = parsed_recovery;
    v6_recovery.effective_profile = Some(eff.clone());
    v6_recovery.validate().unwrap();
    let roundtrip_recovery: SessionRecoverySnapshot =
        serde_json::from_slice(&serde_json::to_vec(&v6_recovery).unwrap()).unwrap();
    assert_eq!(roundtrip_recovery.effective_profile, Some(eff));
    let _ = BTreeMap::<String, u64>::new();
}
