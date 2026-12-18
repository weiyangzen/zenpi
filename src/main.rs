use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use zenpi::ssh::ResolvedHost;
use zenpi::ssh::recovery::SceneRestorer;
use zenpi::ssh::transport::{SshInvocationOptions, build_ssh_argv};
use zenpi::synergy::agent_graph::{
    discover_project_agent_graph, partition_agent_graph, to_json_bytes,
};
use zenpi::synergy::bento::{BentoLayoutSpec, MAX_BENTO_SPEC_BYTES, PresetKind};
use zenpi::synergy::durable::load_checkpoint;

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
        _ => None,
    }
}

fn cmd_layout(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("export") => {
            let kind = args
                .get(1)
                .map(|s| match s.to_ascii_lowercase().as_str() {
                    "project" => Ok(PresetKind::Project),
                    "goal" => Ok(PresetKind::Goal),
                    "learn" => Ok(PresetKind::Learn),
                    "review" => Ok(PresetKind::Review),
                    "session" => Ok(PresetKind::Session),
                    other => Err(format!("unknown preset kind `{other}`")),
                })
                .transpose()?
                .unwrap_or(PresetKind::Project);
            let spec = BentoLayoutSpec::preset_default(kind);
            let bytes = spec.to_json_bytes().map_err(|e| e.to_string())?;
            print!("{}", String::from_utf8_lossy(&bytes));
            Ok(())
        }
        Some("import") => {
            let path = args
                .get(1)
                .ok_or_else(|| "usage: zenpi layout import <path>".to_owned())?;
            let file = std::fs::File::open(path).map_err(|e| format!("open `{path}`: {e}"))?;
            let mut bytes = Vec::new();
            file.take((MAX_BENTO_SPEC_BYTES as u64).saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(|e| format!("read `{path}`: {e}"))?;
            let spec = BentoLayoutSpec::from_json_bytes(&bytes).map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "schema_version": spec.schema_version,
                    "mode": spec.mode,
                })
            );
            Ok(())
        }
        _ => Err("usage: zenpi layout <export [preset] | import <file>>".to_owned()),
    }
}

fn cmd_dag(args: &[String]) -> Result<(), String> {
    if args.first().map(String::as_str) != Some("snapshot") {
        return Err("usage: zenpi dag snapshot [--project <dir>] [--json]".to_owned());
    }
    let mut project = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut as_json = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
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
        let part = partition_agent_graph(&snap);
        println!(
            "zenpi dag snapshot: {} agents ({} independent cards, {} DAG clusters)",
            snap.agents.len(),
            part.independent_cards.len(),
            part.dag_clusters.len()
        );
    }
    Ok(())
}

fn cmd_ssh(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("attach") => {
            let target = args
                .get(1)
                .ok_or_else(|| "usage: zenpi ssh attach <[user@]host[:port]>".to_owned())?;
            let (user, host_port) = match target.rsplit_once('@') {
                Some((u, hp)) => {
                    if u.is_empty() {
                        return Err("invalid ssh user ``".to_owned());
                    }
                    (Some(u.to_owned()), hp)
                }
                None => (None, target.as_str()),
            };
            let (hostname, port) = parse_ssh_host_port(host_port)?;
            if !zenpi::ssh::ssh_word_safe(&hostname) {
                return Err(format!("invalid ssh host `{hostname}`"));
            }
            if let Some(u) = &user
                && !zenpi::ssh::ssh_word_safe(u)
            {
                return Err(format!("invalid ssh user `{u}`"));
            }
            let resolved = ResolvedHost {
                alias: hostname.clone(),
                hostname,
                user,
                port,
                identity_files: Vec::new(),
                proxy_jump: None,
                forward_agent: false,
                server_alive_interval: 10,
                server_alive_count_max: 3,
                connect_timeout: 10,
                user_known_hosts_file: None,
            };
            let opts = SshInvocationOptions::default();
            let argv = build_ssh_argv(&resolved, &opts, None).map_err(|e| e.to_string())?;
            println!("{}", serde_json::json!({ "ok": true, "argv": argv }));
            Ok(())
        }
        Some("recover") => {
            let path = args
                .get(1)
                .ok_or_else(|| "usage: zenpi ssh recover <checkpoint.json>".to_owned())?;
            let cp = load_checkpoint(Path::new(path)).map_err(|e| e.to_string())?;
            let restorer = SceneRestorer::default();
            let plan = restorer
                .plan_from_checkpoint(&cp, None, &BTreeMap::new(), &BTreeSet::new())
                .map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "workspace": plan.workspace.workspace_id,
                    "pty_reattach": plan.pty_actions.len(),
                    "agent_resumes": plan.agent_resumes.len(),
                })
            );
            Ok(())
        }
        _ => Err("usage: zenpi ssh <attach <target> | recover <checkpoint.json>>".to_owned()),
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

fn parse_ssh_host_port(host_port: &str) -> Result<(String, u16), String> {
    if let Some(rest) = host_port.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .ok_or_else(|| format!("unterminated IPv6 host `{host_port}`"))?;
        if host.is_empty() {
            return Err(format!("invalid ssh host `{host_port}`"));
        }
        let port = if after.is_empty() {
            22
        } else if let Some(p) = after.strip_prefix(':') {
            parse_nonzero_ssh_port(p)?
        } else {
            return Err(format!("invalid ssh host/port `{host_port}`"));
        };
        Ok((host.to_owned(), port))
    } else if let Some((host, p)) = host_port.split_once(':') {
        if p.contains(':') {
            return Err(format!("IPv6 host must be bracketed: `{host_port}`"));
        }
        Ok((host.to_owned(), parse_nonzero_ssh_port(p)?))
    } else {
        Ok((host_port.to_owned(), 22))
    }
}
