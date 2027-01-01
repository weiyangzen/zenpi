use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

use zenpi::config::ConfigFile;
use zenpi::slab::LineageReader;
use zenpi::slab::ffi::{backend_name as slab_ffi_backend, is_native_ffi_active};
use zenpi::ssh::recovery::SceneRestorer;
use zenpi::ssh::transport::{
    RemoteBtwRequest, SshInvocationOptions, build_remote_resume_request, build_ssh_argv,
};
use zenpi::ssh::{ResolvedHost, SshConfig, load_ssh_config};
use zenpi::synergy::agent_graph::{
    PartitionOptions, discover_project_agent_graph, partition_agent_graph_with_options,
    to_json_bytes,
};
use zenpi::synergy::bento::{
    BentoLayoutSpec, FreeformLayoutSpec, FreeformNode, LayoutPreset, LivePaneFilter,
    MAX_BENTO_SPEC_BYTES, PageViewMode, PresetKind,
};
use zenpi::synergy::btw_contract::{BtwExecutionTier, BtwRequest};
use zenpi::synergy::durable::{is_retired_goal_cursor_key, load_checkpoint};
use zenpi::synergy::profile::{
    ApprovalLevel, EffectiveProfile, PageProfileOverride, ProjectTabProfile, TabPageProfileSpec,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(handled) = try_synergy_subcommand(&args) {
        return match handled {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("zenpi: {error}");
                ExitCode::FAILURE
            }
        };
    }
    match zenpi::core::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("zenpi: {error}");
            ExitCode::FAILURE
        }
    }
}

fn try_synergy_subcommand(args: &[String]) -> Option<Result<(), String>> {
    match args.first().map(String::as_str) {
        Some("layout") => Some(cmd_layout(&args[1..])),
        Some("dag") => Some(cmd_dag(&args[1..])),
        Some("ssh") => Some(cmd_ssh(&args[1..])),
        Some("profile") => Some(cmd_profile(&args[1..])),
        Some("btw") => Some(cmd_btw(&args[1..])),
        Some("usage") => Some(cmd_usage(&args[1..])),
        _ => None,
    }
}

fn cmd_layout(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("export") => {
            let spec = match args.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
                None | Some("project") => BentoLayoutSpec::preset_default(PresetKind::Project),
                Some("goal") => BentoLayoutSpec::preset_default(PresetKind::Goal),
                Some("learn") => BentoLayoutSpec::preset_default(PresetKind::Learn),
                Some("review") => BentoLayoutSpec::preset_default(PresetKind::Review),
                Some("session") => BentoLayoutSpec::preset_default(PresetKind::Session),
                Some("freeform") => BentoLayoutSpec::freeform_default(FreeformLayoutSpec {
                    root: Some(FreeformNode::leaf("chat")),
                    magnified: None,
                }),
                Some("dashboard") => BentoLayoutSpec::dashboard_default(),
                Some(other) => return Err(format!("unknown layout preset `{other}`")),
            };
            let bytes = spec.to_json_bytes().map_err(|e| e.to_string())?;
            print!("{}", String::from_utf8_lossy(&bytes));
            Ok(())
        }
        Some("import") => {
            let path = args
                .get(1)
                .ok_or_else(|| "usage: zenpi layout import <path> [--out <dest>]".to_owned())?;
            let mut out_path: Option<PathBuf> = None;
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--out" => {
                        i += 1;
                        let dest = args
                            .get(i)
                            .ok_or_else(|| "--out requires a destination path".to_owned())?;
                        out_path = Some(PathBuf::from(dest));
                    }
                    other => return Err(format!("unknown flag `{other}`")),
                }
                i += 1;
            }
            let file = std::fs::File::open(path).map_err(|e| format!("open `{path}`: {e}"))?;
            let mut bytes = Vec::new();
            file.take((MAX_BENTO_SPEC_BYTES as u64).saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(|e| format!("read `{path}`: {e}"))?;
            let spec = BentoLayoutSpec::from_json_bytes(&bytes).map_err(|e| e.to_string())?;
            if let Some(dest) = &out_path {
                let normalized = spec.to_json_bytes().map_err(|e| e.to_string())?;
                if let Some(parent) = dest.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("mkdir `{}`: {e}", parent.display()))?;
                }
                std::fs::write(dest, normalized)
                    .map_err(|e| format!("write `{}`: {e}", dest.display()))?;
            }
            let live_slots = match (spec.mode, spec.preset.as_ref()) {
                (PageViewMode::Preset, Some(p)) => {
                    let filter = LivePaneFilter::default();
                    LayoutPreset::for_tab(p.kind)
                        .panes
                        .into_iter()
                        .filter(|pane| filter.is_live(*pane))
                        .map(|pane| pane.id.as_str().to_owned())
                        .collect::<Vec<_>>()
                }
                _ => Vec::new(),
            };
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "schema_version": spec.schema_version,
                    "mode": spec.mode,
                    "live_slots": live_slots,
                    "written": out_path.as_ref().map(|p| p.display().to_string()),
                })
            );
            Ok(())
        }
        _ => Err("usage: zenpi layout <export [preset|freeform|dashboard] | import <file> [--out <dest>]>".to_owned()),
    }
}

fn cmd_dag(args: &[String]) -> Result<(), String> {
    if args.first().map(String::as_str) != Some("snapshot") {
        return Err(
            "usage: zenpi dag snapshot [--project <dir>] [--json] [--logical-only]".to_owned(),
        );
    }
    let mut project = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut as_json = false;
    let mut logical_only = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--logical-only" => logical_only = true,
            "--project" => {
                i += 1;
                let dir = args
                    .get(i)
                    .ok_or_else(|| "--project requires a directory".to_owned())?;
                project = PathBuf::from(dir);
            }
            other => return Err(format!("unknown flag `{other}`")),
        }
        i += 1;
    }
    let generated_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0);
    let snap = discover_project_agent_graph(&project, generated_ms, Vec::new(), Vec::new());
    if as_json {
        let bytes = to_json_bytes(&snap).map_err(|e| e.to_string())?;
        print!("{}", String::from_utf8_lossy(&bytes));
    } else {
        let opts = if logical_only {
            PartitionOptions::logical_only()
        } else {
            PartitionOptions::default()
        };
        let part = partition_agent_graph_with_options(&snap, &opts);
        println!(
            "zenpi dag snapshot: {} agents ({} independent cards, {} DAG clusters)",
            snap.agents.len(),
            part.independent_cards.len(),
            part.dag_clusters.len()
        );
    }
    Ok(())
}

fn load_optional_ssh_config(explicit: Option<&Path>) -> Result<SshConfig, String> {
    if let Some(path) = explicit {
        return load_ssh_config(path).map_err(|e| format!("ssh config `{}`: {e}", path.display()));
    }
    if let Ok(home) = std::env::var("HOME") {
        let default_path = PathBuf::from(home).join(".ssh/config");
        if default_path.is_file()
            && let Ok(cfg) = load_ssh_config(&default_path)
        {
            return Ok(cfg);
        }
    }
    Ok(SshConfig::default())
}

fn cmd_ssh(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("attach") => {
            let mut target: Option<&str> = None;
            let mut config_path: Option<PathBuf> = None;
            let mut exec_live = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--dry-run" => exec_live = false,
                    "--exec" => exec_live = true,
                    "--config" => {
                        i += 1;
                        let p = args
                            .get(i)
                            .ok_or_else(|| "--config requires a path".to_owned())?;
                        config_path = Some(PathBuf::from(p));
                    }
                    flag if flag.starts_with('-') => return Err(format!("unknown flag `{flag}`")),
                    pos => {
                        if target.is_some() {
                            return Err(format!("unexpected extra argument `{pos}`"));
                        }
                        target = Some(pos);
                    }
                }
                i += 1;
            }
            let target = target.ok_or_else(|| {
                "usage: zenpi ssh attach <[user@]host[:port]> [--config <path>] [--dry-run|--exec]"
                    .to_owned()
            })?;
            let (cli_user, host_port) = match target.rsplit_once('@') {
                Some((u, hp)) => {
                    if u.is_empty() {
                        return Err("invalid ssh user ``".to_owned());
                    }
                    (Some(u.to_owned()), hp)
                }
                None => (None, target),
            };
            let (alias_or_host, cli_port) = parse_ssh_host_port_opt(host_port)?;
            if !zenpi::ssh::ssh_word_safe(&alias_or_host) {
                return Err(format!("invalid ssh host `{alias_or_host}`"));
            }
            if let Some(u) = &cli_user
                && !zenpi::ssh::ssh_word_safe(u)
            {
                return Err(format!("invalid ssh user `{u}`"));
            }
            let cfg = load_optional_ssh_config(config_path.as_deref())?;
            let mut resolved: ResolvedHost = cfg.resolve(&alias_or_host);
            if let Some(u) = cli_user {
                resolved.user = Some(u);
            }
            if let Some(p) = cli_port {
                resolved.port = p;
            }
            let jump_chain = cfg.resolve_jump_chain(&resolved)?;
            let opts = SshInvocationOptions::default();
            let argv = build_ssh_argv(&resolved, &opts, None).map_err(|e| e.to_string())?;
            if exec_live {
                let status = Command::new(&argv[0])
                    .args(&argv[1..])
                    .status()
                    .map_err(|e| format!("spawn ssh: {e}"))?;
                if !status.success() {
                    return Err(format!("ssh exited with status {status}"));
                }
                return Ok(());
            }
            let jump_aliases: Vec<String> = jump_chain.iter().map(|h| h.alias.clone()).collect();
            let identities: Vec<String> = resolved
                .identity_files
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "alias": resolved.alias,
                    "hostname": resolved.hostname,
                    "user": resolved.user,
                    "port": resolved.port,
                    "proxy_jump": resolved.proxy_jump,
                    "jump_chain": jump_aliases,
                    "identity_files": identities,
                    "argv": argv,
                })
            );
            Ok(())
        }
        Some("recover") => {
            let mut path: Option<&str> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--dry-run" | "--resume-jsonl" => {}
                    flag if flag.starts_with('-') => return Err(format!("unknown flag `{flag}`")),
                    pos => {
                        if path.is_some() {
                            return Err(format!("unexpected extra argument `{pos}`"));
                        }
                        path = Some(pos);
                    }
                }
                i += 1;
            }
            let path = path.ok_or_else(|| {
                "usage: zenpi ssh recover <checkpoint.json> [--dry-run]".to_owned()
            })?;
            let cp = load_checkpoint(Path::new(path)).map_err(|e| e.to_string())?;
            let retired_goals_skipped = cp
                .headless_last_sequence
                .keys()
                .filter(|k| is_retired_goal_cursor_key(k))
                .count();
            let restorer = SceneRestorer::default();
            let plan = restorer
                .plan_from_checkpoint(&cp, None, &BTreeMap::new(), &BTreeSet::new())
                .map_err(|e| e.to_string())?;
            let mut resume_frames = Vec::with_capacity(plan.agent_resumes.len());
            for resume in &plan.agent_resumes {
                let frame = build_remote_resume_request(resume.from_sequence)
                    .map_err(|e| e.to_string())?;
                resume_frames.push(serde_json::json!({
                    "agent_id": resume.agent_id,
                    "from_sequence": resume.from_sequence,
                    "jsonl": frame.trim_end(),
                }));
            }
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "workspace": plan.workspace.workspace_id,
                    "pty_reattach": plan.pty_actions.len(),
                    "agent_resumes": plan.agent_resumes.len(),
                    "retired_goals_skipped": retired_goals_skipped,
                    "resume_frames": resume_frames,
                })
            );
            Ok(())
        }
        _ => Err("usage: zenpi ssh <attach <target> [--config <path>] [--dry-run|--exec] | recover <checkpoint.json>>".to_owned()),
    }
}

fn parse_nonzero_ssh_port(raw: &str) -> Result<u16, String> {
    let port = raw
        .parse::<u16>()
        .map_err(|_| format!("invalid ssh port `{raw}`"))?;
    if port == 0 {
        return Err("invalid ssh port `0`: must be between 1 and 65535".to_owned());
    }
    Ok(port)
}

fn parse_ssh_host_port_opt(host_port: &str) -> Result<(String, Option<u16>), String> {
    if let Some(rest) = host_port.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .ok_or_else(|| format!("unterminated IPv6 host `{host_port}`"))?;
        if host.is_empty() {
            return Err(format!("invalid ssh host `{host_port}`"));
        }
        let port = if after.is_empty() {
            None
        } else if let Some(p) = after.strip_prefix(':') {
            Some(parse_nonzero_ssh_port(p)?)
        } else {
            return Err(format!("invalid ssh host/port `{host_port}`"));
        };
        Ok((host.to_owned(), port))
    } else if let Some((host, p)) = host_port.split_once(':') {
        if p.contains(':') {
            return Err(format!("IPv6 host must be bracketed: `{host_port}`"));
        }
        Ok((host.to_owned(), Some(parse_nonzero_ssh_port(p)?)))
    } else {
        Ok((host_port.to_owned(), None))
    }
}

fn default_zenpi_config_path() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".zenpi/config.toml")
    } else {
        PathBuf::from(".zenpi/config.toml")
    }
}

fn load_config_for_cli(path: Option<&Path>) -> Result<(PathBuf, ConfigFile), String> {
    let target = path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_zenpi_config_path);
    if !target.is_file() {
        return Ok((target, ConfigFile::default()));
    }
    let raw = std::fs::read_to_string(&target)
        .map_err(|e| format!("read config `{}`: {e}", target.display()))?;
    let cfg: ConfigFile =
        toml::from_str(&raw).map_err(|e| format!("parse config `{}`: {e}", target.display()))?;
    Ok((target, cfg))
}

fn cmd_profile(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("list") => {
            let mut config_path: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--config" => {
                        i += 1;
                        config_path = Some(PathBuf::from(
                            args.get(i).ok_or_else(|| "--config requires a path".to_owned())?,
                        ));
                    }
                    other => return Err(format!("unknown flag `{other}`")),
                }
                i += 1;
            }
            let (path, cfg) = load_config_for_cli(config_path.as_deref())?;
            let names: Vec<String> = cfg.profiles.keys().cloned().collect();
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "config": path.display().to_string(),
                    "default_profile": cfg.default_profile,
                    "profiles": names,
                    "slab_backend": slab_ffi_backend(),
                    "raisin_slab_native": is_native_ffi_active(),
                })
            );
            Ok(())
        }
        Some("show") => {
            let mut config_path: Option<PathBuf> = None;
            let mut tab_approval: Option<ApprovalLevel> = None;
            let mut page_approval: Option<ApprovalLevel> = None;
            let mut tab_model: Option<String> = None;
            let mut page_model: Option<String> = None;
            let mut explicit_confirm = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--config" => {
                        i += 1;
                        config_path = Some(PathBuf::from(
                            args.get(i).ok_or_else(|| "--config requires a path".to_owned())?,
                        ));
                    }
                    "--tab-approval" => {
                        i += 1;
                        let raw = args
                            .get(i)
                            .ok_or_else(|| "--tab-approval requires a level".to_owned())?;
                        tab_approval = Some(
                            ApprovalLevel::parse(raw)
                                .ok_or_else(|| format!("invalid approval level `{raw}`"))?,
                        );
                    }
                    "--page-approval" => {
                        i += 1;
                        let raw = args
                            .get(i)
                            .ok_or_else(|| "--page-approval requires a level".to_owned())?;
                        page_approval = Some(
                            ApprovalLevel::parse(raw)
                                .ok_or_else(|| format!("invalid approval level `{raw}`"))?,
                        );
                    }
                    "--tab-model" => {
                        i += 1;
                        tab_model = Some(
                            args.get(i)
                                .ok_or_else(|| "--tab-model requires a model".to_owned())?
                                .clone(),
                        );
                    }
                    "--page-model" => {
                        i += 1;
                        page_model = Some(
                            args.get(i)
                                .ok_or_else(|| "--page-model requires a model".to_owned())?
                                .clone(),
                        );
                    }
                    "--confirm" => explicit_confirm = true,
                    other => return Err(format!("unknown flag `{other}`")),
                }
                i += 1;
            }
            let (_, cfg) = load_config_for_cli(config_path.as_deref())?;
            let global = cfg.global_profile_defaults(None);
            let tab = ProjectTabProfile {
                approval_mode: tab_approval,
                model: tab_model,
                ..ProjectTabProfile::default()
            };
            let page = PageProfileOverride {
                approval_mode: page_approval,
                model: page_model,
                ..PageProfileOverride::default()
            };
            let effective = EffectiveProfile::resolve(
                &global,
                Some(&tab),
                Some(&page),
                explicit_confirm,
            )
            .map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "schema_version": TabPageProfileSpec::default().schema_version,
                    "effective": effective,
                    "approval_clamped": effective.approval_clamped,
                })
            );
            Ok(())
        }
        Some("set") => {
            let mut scope = "tab".to_owned();
            let mut approval: Option<ApprovalLevel> = None;
            let mut model: Option<String> = None;
            let mut out_path: Option<PathBuf> = None;
            let mut explicit_confirm = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--scope" => {
                        i += 1;
                        scope = args
                            .get(i)
                            .ok_or_else(|| "--scope requires tab|page".to_owned())?
                            .clone();
                    }
                    "--approval" => {
                        i += 1;
                        let raw = args
                            .get(i)
                            .ok_or_else(|| "--approval requires a level".to_owned())?;
                        approval = Some(
                            ApprovalLevel::parse(raw)
                                .ok_or_else(|| format!("invalid approval level `{raw}`"))?,
                        );
                    }
                    "--model" => {
                        i += 1;
                        model = Some(
                            args.get(i)
                                .ok_or_else(|| "--model requires a model name".to_owned())?
                                .clone(),
                        );
                    }
                    "--out" => {
                        i += 1;
                        out_path = Some(PathBuf::from(
                            args.get(i).ok_or_else(|| "--out requires a path".to_owned())?,
                        ));
                    }
                    "--confirm" => explicit_confirm = true,
                    other => return Err(format!("unknown flag `{other}`")),
                }
                i += 1;
            }
            let mut spec = TabPageProfileSpec::default();
            match scope.as_str() {
                "tab" => {
                    spec.tab = Some(ProjectTabProfile {
                        approval_mode: approval,
                        model,
                        ..ProjectTabProfile::default()
                    });
                }
                "page" => {
                    spec.page = Some(PageProfileOverride {
                        approval_mode: approval,
                        model,
                        ..PageProfileOverride::default()
                    });
                }
                other => return Err(format!("invalid --scope `{other}` (expected tab or page)")),
            }
            let effective = spec.resolve(explicit_confirm).map_err(|e| e.to_string())?;
            let bytes = serde_json::to_vec_pretty(&spec).map_err(|e| e.to_string())?;
            if let Some(dest) = &out_path {
                if let Some(parent) = dest.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("mkdir `{}`: {e}", parent.display()))?;
                }
                std::fs::write(dest, &bytes)
                    .map_err(|e| format!("write `{}`: {e}", dest.display()))?;
            }
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "scope": scope,
                    "effective": effective,
                    "written": out_path.as_ref().map(|p| p.display().to_string()),
                })
            );
            Ok(())
        }
        _ => Err(
            "usage: zenpi profile <list [--config <path>] | show [--tab-approval <lvl>] [--page-approval <lvl>] [--confirm] | set --scope <tab|page> [--model <m>] [--approval <lvl>] [--out <file>]>"
                .to_owned(),
        ),
    }
}

fn cmd_btw(args: &[String]) -> Result<(), String> {
    let mut parent: Option<String> = None;
    let mut session_dir: Option<PathBuf> = None;
    let mut remote_uri: Option<String> = None;
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--parent" => {
                i += 1;
                parent = Some(
                    args.get(i)
                        .ok_or_else(|| "--parent requires a session id".to_owned())?
                        .clone(),
                );
            }
            "--session-dir" => {
                i += 1;
                session_dir =
                    Some(PathBuf::from(args.get(i).ok_or_else(|| {
                        "--session-dir requires a directory".to_owned()
                    })?));
            }
            "--remote" => {
                i += 1;
                remote_uri = Some(
                    args.get(i)
                        .ok_or_else(|| "--remote requires an ssh:// URI".to_owned())?
                        .clone(),
                );
            }
            "--dry-run" => {}
            flag if flag.starts_with('-') => return Err(format!("unknown flag `{flag}`")),
            part => prompt_parts.push(part.to_owned()),
        }
        i += 1;
    }
    let parent_id = parent.ok_or_else(|| {
        "usage: zenpi btw --parent <session_id> [--session-dir <dir> | --remote <ssh://...>] <prompt>"
            .to_owned()
    })?;
    let prompt = prompt_parts.join(" ");
    if prompt.trim().is_empty() {
        return Err("zenpi btw requires a non-empty prompt".to_owned());
    }
    let req = BtwRequest::new(format!("cli-btw-{parent_id}"), parent_id.clone(), prompt);
    req.validate().map_err(|e| e.to_string())?;
    let tier = if remote_uri.is_some() {
        BtwExecutionTier::RemoteHeadlessJsonl
    } else {
        BtwExecutionTier::IntraProcessReadOnly
    };
    if let Some(uri) = remote_uri {
        let wire = RemoteBtwRequest::new(&uri, req).map_err(|e| e.to_string())?;
        let jsonl = wire.to_lf_jsonl().map_err(|e| e.to_string())?;
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "tier": tier,
                "parent_session_id": parent_id,
                "remote_uri": uri,
                "local_mmap_attempted": false,
                "jsonl": jsonl.trim_end(),
            })
        );
        return Ok(());
    }
    let mut prefix_entries: usize = 0;
    let mut extent_count: usize = 0;
    if let Some(dir) = &session_dir {
        let reader =
            LineageReader::open(dir).map_err(|e| format!("open slab `{}`: {e}", dir.display()))?;
        prefix_entries = reader.spine.entries().len();
        extent_count = reader.snapshot.extent_count();
    }
    println!(
        "{}",
        serde_json::json!({
            "ok": true,
            "tier": tier,
            "parent_session_id": parent_id,
            "prompt": req.question,
            "prefix_entries": prefix_entries,
            "extent_count": extent_count,
            "slab_backend": slab_ffi_backend(),
            "raisin_slab_native": is_native_ffi_active(),
            "read_only": matches!(tier, BtwExecutionTier::IntraProcessReadOnly),
        })
    );
    Ok(())
}

fn cmd_usage(args: &[String]) -> Result<(), String> {
    let mut as_json = false;
    let mut since: Option<String> = None;
    let mut until: Option<String> = None;
    let mut root: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--since" => {
                i += 1;
                since = Some(
                    args.get(i)
                        .ok_or_else(|| "--since requires YYYY-MM-DD".to_owned())?
                        .clone(),
                );
            }
            "--until" => {
                i += 1;
                until = Some(
                    args.get(i)
                        .ok_or_else(|| "--until requires YYYY-MM-DD".to_owned())?
                        .clone(),
                );
            }
            "--root" => {
                i += 1;
                root =
                    Some(PathBuf::from(args.get(i).ok_or_else(|| {
                        "--root requires a directory path".to_owned()
                    })?));
            }
            "-h" | "--help" => {
                println!(
                    "usage: zenpi usage [--json] [--since YYYY-MM-DD] [--until YYYY-MM-DD] [--root PATH]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown flag `{other}`")),
        }
        i += 1;
    }
    let root = root
        .or_else(zenpi::usage_ledger::default_usage_root)
        .ok_or_else(|| "unable to determine usage directory; pass --root PATH".to_owned())?;
    let report =
        zenpi::usage_ledger::aggregate_usage_dir(&root, since.as_deref(), until.as_deref())
            .map_err(|e| format!("scan usage `{}`: {e}", root.display()))?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        print!("{}", zenpi::usage_ledger::format_usage_human(&report));
    }
    Ok(())
}
