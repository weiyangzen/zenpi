//! CLI option parsing, subcommand dispatch, and host bootstrap (`tui` / `solo` / `headless`).

use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};

use super::cli_auth::{
    command_source_destination, make_backend, print_auth_add_report, print_config_status,
    print_help, print_session_summary, read_api_key_from_stdin, run_cli_codex_login,
};
use super::session_ops::{default_resource_paths, display_option};
use super::{Agent, AgentError};
use crate::{error::ZenpiError, session::SessionStore};

/// Runtime mode.  There are intentionally only these three variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    Tui,
    Solo,
    Headless,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOptions {
    #[cfg(feature = "remote")]
    pub host_pair: Option<crate::host_pair::HostPairOptions>,
    pub mode: RunMode,
    /// Whether `--mode`, `--tui`, `--solo`, or `--headless` was explicitly passed.
    pub mode_explicit: bool,
    pub session: PathBuf,
    /// `-s NAME|ID`: resolve a cached session by operator name or session id
    /// instead of opening a literal path (ZS1-178).
    pub session_ref: Option<String>,
    /// `--session PATH` or `ZENPI_SESSION` named the journal explicitly.
    /// Otherwise each launch starts a fresh per-run session (ZE-236).
    pub session_explicit: bool,
    /// `-c/--continue`: reopen the newest session recorded for this cwd.
    pub continue_last: bool,
    /// `--no-session`: an ephemeral journal removed when the process exits.
    pub no_session: bool,
    /// `--auto`: auto-allow every approval in every zone (ZS1-180). The
    /// policy is `Never`, so side effects still respect the tool policy and
    /// blueprint gates and remain auditable.
    pub auto: bool,
    /// `--max-tool-iterations N`: per-turn tool budget (ZS1-184), 1..=10000;
    /// defaults to 1000 so long-horizon turns are not truncated.
    pub max_tool_iterations: usize,
    /// `--tools a,b`: advertise exactly these builtin tools (ZE-214).
    pub tools: Option<Vec<String>>,
    /// `--eof-drain-secs N`: headless drain bound after stdin EOF (ZE-242);
    /// overrides `ZENPI_HEADLESS_EOF_DRAIN_SECS`.
    pub eof_drain_secs: Option<u64>,
    pub backend: String,
    pub backend_explicit: bool,
    pub profile: Option<String>,
    pub model: Option<String>,
    pub command: Option<CliCommand>,
    pub command_value: Option<String>,
    pub command_value2: Option<String>,
    pub retain_newest: Option<usize>,
    pub older_than_seconds: Option<u64>,
    /// `--alias NAME` for the auth management commands.
    pub alias: Option<String>,
    /// `--stdin` for `config add auth apikey`: the key is read from standard
    /// input rather than the argument list.
    pub stdin: bool,
    /// `--device` / `--no-browser` for `config add auth codex`.
    pub device: bool,
    pub no_browser: bool,
    /// `--wire` / `--header` narrow which route an added API key authorizes.
    pub wire_api: Option<String>,
    pub auth_header: Option<String>,
    pub json: bool,
    pub yes: bool,
    pub help: bool,
    /// `--version` / `-V`: print version + target platform and exit 0 immediately.
    pub version: bool,
    /// `--auto-resume`: reopen latest workspace session if present, else create fresh.
    pub auto_resume: bool,
    /// `--slim-events`: zero-DOM minimal streaming delta envelopes in headless mode.
    pub slim_events: bool,
    /// `--no-usage-ledger`: disable built-in Pi-v3 usage-only ledger.
    pub no_usage_ledger: bool,
    /// `--max-resident-sessions N`: pinned-active LRU cap for multi-session headless mode.
    pub max_resident_sessions: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliCommand {
    ConfigImportCodex,
    ConfigDoctor,
    ConfigList,
    ConfigUse,
    ConfigAuthList,
    ConfigAddAuthCodex,
    ConfigAddAuthApikey,
    PairImportCodex,
    PairStatus,
    PairRevoke,
    SessionList,
    SessionInspect,
    SessionFork,
    SessionExport,
    SessionImport,
    SessionGc,
    ExtensionList,
    ExtensionInstall,
    ExtensionRemove,
    ExtensionDisable,
    ExtensionEnable,
    ExtensionUpgrade,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            #[cfg(feature = "remote")]
            host_pair: None,
            mode: RunMode::Tui,
            mode_explicit: false,
            session: SessionStore::default_path(),
            session_ref: None,
            session_explicit: std::env::var("ZENPI_SESSION")
                .is_ok_and(|value| !value.trim().is_empty()),
            continue_last: false,
            no_session: false,
            auto: false,
            max_tool_iterations: 1000,
            tools: None,
            eof_drain_secs: None,
            backend: "openai".into(),
            backend_explicit: false,
            profile: None,
            model: None,
            command: None,
            command_value: None,
            command_value2: None,
            retain_newest: None,
            older_than_seconds: None,
            alias: None,
            stdin: false,
            device: false,
            no_browser: false,
            wire_api: None,
            auth_header: None,
            json: false,
            yes: false,
            help: false,
            version: false,
            auto_resume: false,
            slim_events: false,
            no_usage_ledger: false,
            max_resident_sessions: None,
        }
    }
}

/// Resolve the third selector token of `config auth …` / `config add auth …`.
/// Returns `None` for the two-level commands, leaving their arguments alone.
fn nested_command(
    group: &str,
    action: &str,
    args: &mut std::iter::Peekable<impl Iterator<Item = String>>,
) -> Result<Option<CliCommand>, ZenpiError> {
    match (group, action) {
        ("config", "auth") => {
            let selector = args
                .next()
                .ok_or_else(|| ZenpiError::arguments("config auth requires an action"))?;
            match selector.as_str() {
                "list" => Ok(Some(CliCommand::ConfigAuthList)),
                _ => Err(ZenpiError::arguments(format!(
                    "unknown config auth action `{selector}`"
                ))),
            }
        }
        ("config", "add") => {
            let target = args
                .next()
                .ok_or_else(|| ZenpiError::arguments("config add requires a target"))?;
            if target != "auth" {
                return Err(ZenpiError::arguments(format!(
                    "unknown config add target `{target}`"
                )));
            }
            let method = args
                .next()
                .ok_or_else(|| ZenpiError::arguments("config add auth requires codex or apikey"))?;
            match method.as_str() {
                "codex" => Ok(Some(CliCommand::ConfigAddAuthCodex)),
                "apikey" => Ok(Some(CliCommand::ConfigAddAuthApikey)),
                _ => Err(ZenpiError::arguments(format!(
                    "unknown config add auth method `{method}`"
                ))),
            }
        }
        _ => Ok(None),
    }
}

fn is_auth_add(command: Option<CliCommand>) -> bool {
    matches!(
        command,
        Some(CliCommand::ConfigAddAuthCodex | CliCommand::ConfigAddAuthApikey)
    )
}

fn lookup_command(group: &str, action: &str) -> Result<CliCommand, ZenpiError> {
    Ok(match (group, action) {
        ("config", "import-codex") => CliCommand::ConfigImportCodex,
        ("config", "doctor") => CliCommand::ConfigDoctor,
        ("config", "list") => CliCommand::ConfigList,
        ("config", "use") => CliCommand::ConfigUse,
        ("pair", "import-codex") => CliCommand::PairImportCodex,
        ("pair", "status") => CliCommand::PairStatus,
        ("pair", "revoke") => CliCommand::PairRevoke,
        ("session", "list") => CliCommand::SessionList,
        ("session", "inspect") => CliCommand::SessionInspect,
        ("session", "fork") => CliCommand::SessionFork,
        ("session", "export") => CliCommand::SessionExport,
        ("session", "import") => CliCommand::SessionImport,
        ("session", "gc") => CliCommand::SessionGc,
        ("extension", "list") => CliCommand::ExtensionList,
        ("extension", "install") => CliCommand::ExtensionInstall,
        ("extension", "remove") => CliCommand::ExtensionRemove,
        ("extension", "disable") => CliCommand::ExtensionDisable,
        ("extension", "enable") => CliCommand::ExtensionEnable,
        ("extension", "upgrade") => CliCommand::ExtensionUpgrade,
        _ => {
            return Err(ZenpiError::arguments(format!(
                "unknown {group} action `{action}`"
            )));
        }
    })
}

pub fn parse_args<I, S>(args: I) -> Result<CliOptions, ZenpiError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut options = CliOptions::default();
    let mut args = args.into_iter().map(Into::into).peekable();
    #[cfg(not(feature = "remote"))]
    if args.peek().is_some_and(|argument| argument == "host") {
        return Err(ZenpiError::arguments(
            "host requires a zenpi build with the remote feature",
        ));
    }
    #[cfg(feature = "remote")]
    if args.peek().is_some_and(|argument| argument == "host") {
        args.next();
        let serve = match args.next().as_deref() {
            Some("pair") => false,
            Some("serve") => true,
            _ => return Err(ZenpiError::arguments("host requires pair or serve")),
        };
        let mut pair = crate::host_pair::HostPairOptions::parse(args)?;
        pair.serve = serve;
        options.host_pair = Some(pair);
        return Ok(options);
    }
    if args.peek().is_some_and(|argument| {
        matches!(
            argument.as_str(),
            "config" | "pair" | "session" | "extension"
        )
    }) {
        let group = args.next().unwrap_or_default();
        let action = args
            .next()
            .ok_or_else(|| ZenpiError::arguments(format!("{group} requires an action")))?;
        // `config auth …` and `config add auth …` carry a third selector token
        // before the flags.
        if let Some(command) = nested_command(&group, &action, &mut args)? {
            options.command = Some(command);
        } else {
            options.command = Some(lookup_command(&group, &action)?);
        }
        while let Some(argument) = args.next() {
            match argument.as_str() {
                "--json"
                    if matches!(
                        options.command,
                        Some(
                            CliCommand::ConfigDoctor
                                | CliCommand::ConfigList
                                | CliCommand::ConfigAuthList
                                | CliCommand::ConfigAddAuthApikey
                                | CliCommand::PairStatus
                                | CliCommand::SessionList
                                | CliCommand::SessionInspect
                                | CliCommand::ExtensionList
                        )
                    ) =>
                {
                    options.json = true;
                }
                "--alias" if is_auth_add(options.command) => {
                    options.alias = Some(
                        args.next()
                            .ok_or_else(|| ZenpiError::arguments("--alias requires a name"))?,
                    );
                }
                "--stdin" if options.command == Some(CliCommand::ConfigAddAuthApikey) => {
                    options.stdin = true;
                }
                "--wire" if is_auth_add(options.command) => {
                    options.wire_api = Some(
                        args.next()
                            .ok_or_else(|| ZenpiError::arguments("--wire requires a protocol"))?,
                    );
                }
                "--header" if is_auth_add(options.command) => {
                    options.auth_header = Some(
                        args.next()
                            .ok_or_else(|| ZenpiError::arguments("--header requires a policy"))?,
                    );
                }
                "--device" if options.command == Some(CliCommand::ConfigAddAuthCodex) => {
                    options.device = true;
                }
                "--no-browser" if options.command == Some(CliCommand::ConfigAddAuthCodex) => {
                    options.no_browser = true;
                }
                // Positional values for the auth commands must not swallow an
                // unrecognized flag: a stray `--json` would silently become a
                // login's optional email and start a real flow.
                value
                    if is_auth_add(options.command)
                        && !value.starts_with('-')
                        && options.command_value.is_none() =>
                {
                    options.command_value = Some(value.to_owned());
                }
                value
                    if options.command == Some(CliCommand::ConfigAddAuthApikey)
                        && !value.starts_with('-')
                        && options.command_value2.is_none() =>
                {
                    options.command_value2 = Some(value.to_owned());
                }
                "--yes"
                    if matches!(
                        options.command,
                        Some(CliCommand::PairRevoke | CliCommand::SessionGc)
                    ) =>
                {
                    options.yes = true;
                }
                "--json" if options.command == Some(CliCommand::PairRevoke) => {
                    options.json = true;
                }
                // The auth management commands take their profile from
                // --alias and their own positional arguments; --profile would
                // silently overwrite one of them.
                "--profile"
                    if !is_auth_add(options.command)
                        && options.command != Some(CliCommand::ConfigAuthList) =>
                {
                    options.command_value = Some(
                        args.next()
                            .ok_or_else(|| ZenpiError::arguments("--profile requires a name"))?,
                    );
                }
                "--model" if is_auth_add(options.command) => {
                    options.model = Some(
                        args.next()
                            .ok_or_else(|| ZenpiError::arguments("--model requires a name"))?,
                    );
                }
                value
                    if matches!(options.command, Some(CliCommand::ConfigUse))
                        && options.command_value.is_none() =>
                {
                    options.command_value = Some(value.to_owned());
                }
                "--retain-newest" if matches!(options.command, Some(CliCommand::SessionGc)) => {
                    let value = args.next().ok_or_else(|| {
                        ZenpiError::arguments("--retain-newest requires a number")
                    })?;
                    let parsed = value.parse::<usize>().map_err(|_| {
                        ZenpiError::arguments("--retain-newest must be a non-negative integer")
                    })?;
                    if parsed > crate::slash::MAX_SESSION_GC_RETAIN_NEWEST {
                        return Err(ZenpiError::arguments(format!(
                            "--retain-newest must be at most {}",
                            crate::slash::MAX_SESSION_GC_RETAIN_NEWEST
                        )));
                    }
                    options.retain_newest = Some(parsed);
                }
                "--older-than-seconds"
                    if matches!(options.command, Some(CliCommand::SessionGc)) =>
                {
                    let value = args.next().ok_or_else(|| {
                        ZenpiError::arguments("--older-than-seconds requires a number")
                    })?;
                    let parsed = value.parse::<u64>().map_err(|_| {
                        ZenpiError::arguments("--older-than-seconds must be a non-negative integer")
                    })?;
                    if parsed > crate::slash::MAX_SESSION_GC_AGE_SECONDS {
                        return Err(ZenpiError::arguments(format!(
                            "--older-than-seconds must be at most {}",
                            crate::slash::MAX_SESSION_GC_AGE_SECONDS
                        )));
                    }
                    options.older_than_seconds = Some(parsed);
                }
                value
                    if matches!(
                        options.command,
                        Some(
                            CliCommand::SessionInspect
                                | CliCommand::SessionFork
                                | CliCommand::SessionExport
                                | CliCommand::SessionImport
                        )
                    ) && options.command_value.is_none() =>
                {
                    options.command_value = Some(value.to_owned());
                }
                value
                    if matches!(
                        options.command,
                        Some(
                            CliCommand::ExtensionInstall
                                | CliCommand::ExtensionRemove
                                | CliCommand::ExtensionDisable
                                | CliCommand::ExtensionEnable
                                | CliCommand::ExtensionUpgrade
                        )
                    ) && options.command_value.is_none() =>
                {
                    options.command_value = Some(value.to_owned());
                }
                value
                    if matches!(
                        options.command,
                        Some(
                            CliCommand::SessionFork
                                | CliCommand::SessionExport
                                | CliCommand::SessionImport
                        )
                    ) && options.command_value2.is_none() =>
                {
                    options.command_value2 = Some(value.to_owned());
                }
                _ => {
                    return Err(ZenpiError::arguments(format!(
                        "unsupported argument for {group} {action}: `{argument}`"
                    )));
                }
            }
        }
        if matches!(options.command, Some(CliCommand::ConfigUse)) && options.command_value.is_none()
        {
            return Err(ZenpiError::arguments("config use requires a profile name"));
        }
        if matches!(options.command, Some(CliCommand::PairRevoke)) && !options.yes {
            return Err(ZenpiError::arguments(
                "pair revoke requires --yes confirmation",
            ));
        }
        if matches!(options.command, Some(CliCommand::SessionInspect))
            && options.command_value.is_none()
        {
            return Err(ZenpiError::arguments("session inspect requires PATH"));
        }
        if options.command == Some(CliCommand::ConfigAddAuthApikey) {
            if options.command_value.is_none() || options.command_value2.is_none() {
                return Err(ZenpiError::arguments(
                    "config add auth apikey requires BASE_URL and PROVIDER",
                ));
            }
            if !options.stdin {
                return Err(ZenpiError::arguments(
                    "config add auth apikey requires --stdin; keys are never taken from the argument list",
                ));
            }
        }
        if options.command == Some(CliCommand::ConfigAddAuthCodex)
            && options.device
            && options.no_browser
        {
            return Err(ZenpiError::arguments(
                "--device and --no-browser select different login flows",
            ));
        }
        if matches!(
            options.command,
            Some(
                CliCommand::ExtensionInstall
                    | CliCommand::ExtensionRemove
                    | CliCommand::ExtensionDisable
                    | CliCommand::ExtensionEnable
                    | CliCommand::ExtensionUpgrade
            )
        ) && options.command_value.is_none()
        {
            return Err(ZenpiError::arguments(format!(
                "extension {action} requires a source path or extension name"
            )));
        }
        if matches!(
            options.command,
            Some(CliCommand::SessionFork | CliCommand::SessionExport | CliCommand::SessionImport)
        ) && (options.command_value.is_none() || options.command_value2.is_none())
        {
            return Err(ZenpiError::arguments(format!(
                "session {action} requires SOURCE and DESTINATION"
            )));
        }
        if matches!(options.command, Some(CliCommand::SessionGc))
            && (!options.yes
                || options.retain_newest.is_none()
                || options.older_than_seconds.is_none())
        {
            return Err(ZenpiError::arguments(
                "session gc requires --retain-newest N --older-than-seconds N --yes",
            ));
        }
        return Ok(options);
    }
    while let Some(argument) = args.next() {
        let (flag, inline) = argument
            .split_once('=')
            .map_or((argument.as_str(), None), |(flag, value)| {
                (flag, Some(value))
            });
        match flag {
            "--help" | "-h" => options.help = true,
            "--version" | "-V" => {
                if inline.is_some() {
                    return Err(ZenpiError::arguments("--version does not take a value"));
                }
                options.version = true;
            }
            "--auto-resume" => {
                if inline.is_some() {
                    return Err(ZenpiError::arguments("--auto-resume does not take a value"));
                }
                options.auto_resume = true;
                options.continue_last = true;
            }
            "--slim-events" => {
                if inline.is_some() {
                    return Err(ZenpiError::arguments("--slim-events does not take a value"));
                }
                options.slim_events = true;
            }
            "--no-usage-ledger" => {
                if inline.is_some() {
                    return Err(ZenpiError::arguments(
                        "--no-usage-ledger does not take a value",
                    ));
                }
                options.no_usage_ledger = true;
            }
            "--max-resident-sessions" => {
                let value = inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| {
                        ZenpiError::arguments("--max-resident-sessions requires an integer 1..=128")
                    })?;
                let n = value.trim().parse::<usize>().map_err(|_| {
                    ZenpiError::arguments("--max-resident-sessions must be an integer")
                })?;
                if !(1..=128).contains(&n) {
                    return Err(ZenpiError::arguments(
                        "--max-resident-sessions must be between 1 and 128",
                    ));
                }
                options.max_resident_sessions = Some(n);
            }
            "--headless" => {
                if inline.is_some() {
                    return Err(ZenpiError::arguments("--headless does not take a value"));
                }
                options.mode = RunMode::Headless;
                options.mode_explicit = true;
            }
            "--tui" => {
                if inline.is_some() {
                    return Err(ZenpiError::arguments("--tui does not take a value"));
                }
                options.mode = RunMode::Tui;
                options.mode_explicit = true;
            }
            "--solo" => {
                if inline.is_some() {
                    return Err(ZenpiError::arguments("--solo does not take a value"));
                }
                options.mode = RunMode::Solo;
                options.mode_explicit = true;
            }
            "--mode" => {
                let value = inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| {
                        ZenpiError::arguments("--mode requires tui, solo, or headless")
                    })?;
                options.mode = match value.as_str() {
                    "tui" => RunMode::Tui,
                    "solo" => RunMode::Solo,
                    "headless" => RunMode::Headless,
                    _ => {
                        return Err(ZenpiError::arguments(
                            "--mode must be tui, solo, or headless",
                        ));
                    }
                };
                options.mode_explicit = true;
            }
            "--session" => {
                let value = inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| ZenpiError::arguments("--session requires a path"))?;
                if value.trim().is_empty() {
                    return Err(ZenpiError::arguments("--session path is empty"));
                }
                options.session = PathBuf::from(value);
                options.session_explicit = true;
            }
            "-c" | "--continue" => {
                if inline.is_some() {
                    return Err(ZenpiError::arguments("--continue does not take a value"));
                }
                options.continue_last = true;
            }
            "--no-session" => {
                if inline.is_some() {
                    return Err(ZenpiError::arguments("--no-session does not take a value"));
                }
                options.no_session = true;
            }
            "--max-tool-iterations" => {
                let value = inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| {
                        ZenpiError::arguments("--max-tool-iterations requires a number")
                    })?;
                let iterations = value.trim().parse::<usize>().map_err(|_| {
                    ZenpiError::arguments("--max-tool-iterations must be an integer")
                })?;
                if !(1..=10_000).contains(&iterations) {
                    return Err(ZenpiError::arguments(
                        "--max-tool-iterations must be between 1 and 10000",
                    ));
                }
                options.max_tool_iterations = iterations;
            }
            "--tools" => {
                let value = inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| ZenpiError::arguments("--tools requires a,b names"))?;
                let names =
                    crate::tools::parse_builtin_allowlist(&value).map_err(ZenpiError::arguments)?;
                options.tools = Some(names);
            }
            "--eof-drain-secs" => {
                let value = inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| ZenpiError::arguments("--eof-drain-secs requires a number"))?;
                let seconds = value.trim().parse::<u64>().map_err(|_| {
                    ZenpiError::arguments("--eof-drain-secs must be a whole number of seconds")
                })?;
                options.eof_drain_secs = Some(seconds);
            }
            "--auto" => {
                if inline.is_some() {
                    return Err(ZenpiError::arguments("--auto does not take a value"));
                }
                options.auto = true;
            }
            "-s" => {
                let value = inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| ZenpiError::arguments("-s requires a session name or id"))?;
                let value = value.trim();
                if value.is_empty() {
                    return Err(ZenpiError::arguments("-s session reference is empty"));
                }
                options.session_ref = Some(value.to_owned());
            }
            "--backend" => {
                options.backend = inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| ZenpiError::arguments("--backend requires echo or openai"))?;
                options.backend_explicit = true;
                if options.backend.trim().is_empty()
                    || options.backend.chars().any(char::is_control)
                {
                    return Err(ZenpiError::arguments("--backend name is invalid"));
                }
            }
            "--model" => {
                let model = inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| ZenpiError::arguments("--model requires a name"))?;
                if model.trim().is_empty()
                    || model.len() > 256
                    || model.chars().any(char::is_control)
                {
                    return Err(ZenpiError::arguments(
                        "--model must be non-empty and at most 256 bytes",
                    ));
                }
                options.model = Some(model);
            }
            "--profile" => {
                let profile = inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| ZenpiError::arguments("--profile requires a name"))?;
                if profile.trim().is_empty()
                    || profile.len() > 128
                    || !profile.chars().all(|character| {
                        character.is_ascii_alphanumeric() || "_-".contains(character)
                    })
                {
                    return Err(ZenpiError::arguments(
                        "--profile must use only letters, digits, `_`, or `-` and be at most 128 bytes",
                    ));
                }
                options.profile = Some(profile);
            }
            other if other.starts_with('-') => {
                return Err(ZenpiError::arguments(format!("unknown option `{other}`")));
            }
            other => {
                return Err(ZenpiError::arguments(format!(
                    "unexpected argument `{other}`"
                )));
            }
        }
    }
    Ok(options)
}

/// Binary entry point shared with tests and embedders.
pub fn run() -> Result<(), ZenpiError> {
    let mut options = parse_args(env::args().skip(1))?;
    #[cfg(feature = "remote")]
    if let Some(pair) = options.host_pair {
        return crate::host_pair::run(pair);
    }
    if options.help {
        print_help();
        return Ok(());
    }
    if options.version {
        println!(
            "zenpi {} ({}/{})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        return Ok(());
    }
    if let Some(command) = options.command {
        return match command {
            CliCommand::ConfigImportCodex | CliCommand::PairImportCodex => {
                let summary = match options.command_value.as_deref() {
                    Some(profile) => crate::config::import_codex_profile(profile)?,
                    None => crate::config::import_codex()?,
                };
                println!("{}", summary.display());
                Ok(())
            }
            CliCommand::ConfigAuthList => {
                let paths = crate::config::ConfigPaths::discover()?;
                let entries = crate::config::auth_list(&paths)?;
                if options.json {
                    println!(
                        "{}",
                        serde_json::to_string(&entries)
                            .map_err(|error| ZenpiError::Message(error.to_string()))?
                    );
                } else if entries.is_empty() {
                    println!("no stored credentials");
                } else {
                    for entry in &entries {
                        println!(
                            "{} provider={} kind={} state={} revision={} expires_at={} profiles={}",
                            entry.credential_id,
                            entry.provider,
                            entry.kind,
                            entry.state,
                            entry.revision,
                            display_option(
                                entry
                                    .expires_at_ms
                                    .map(|value| value.to_string())
                                    .as_deref()
                            ),
                            if entry.profiles.is_empty() {
                                "-".to_owned()
                            } else {
                                entry.profiles.join(",")
                            }
                        );
                    }
                }
                Ok(())
            }
            CliCommand::ConfigAddAuthApikey => {
                let base_url = options.command_value.clone().unwrap_or_default();
                let provider = options.command_value2.clone().unwrap_or_default();
                // Read the key before touching anything on disk: a cancelled or
                // empty read must not leave a credential behind.
                let key = read_api_key_from_stdin()?;
                let paths = crate::config::ConfigPaths::discover()?;
                let report = crate::config::add_auth_apikey(
                    &paths,
                    &base_url,
                    &provider,
                    key,
                    crate::config::ApiKeyProfile {
                        alias: options.alias.as_deref(),
                        model: options.model.as_deref(),
                        wire: options.wire_api.as_deref(),
                        auth_header: options.auth_header.as_deref(),
                    },
                )?;
                print_auth_add_report(&report, options.json)?;
                if let Some(error) = &report.binding_error {
                    return Err(ZenpiError::Message(format!(
                        "credential {} was stored but profile `{}` was not bound: {error}",
                        report.credential_id, report.alias
                    )));
                }
                Ok(())
            }
            CliCommand::ConfigAddAuthCodex => {
                let paths = crate::config::ConfigPaths::discover()?;
                run_cli_codex_login(
                    &paths,
                    options.device,
                    options.no_browser,
                    options.alias.as_deref(),
                    options.model.as_deref(),
                )?;
                Ok(())
            }
            CliCommand::ConfigDoctor | CliCommand::PairStatus => {
                let paths = crate::config::ConfigPaths::discover()?;
                let report =
                    crate::config::status_for_profile(&paths, options.command_value.as_deref())?;
                if options.json {
                    let mut val = serde_json::to_value(&report)
                        .map_err(|error| ZenpiError::Message(error.to_string()))?;
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert(
                            "version".into(),
                            serde_json::json!(env!("CARGO_PKG_VERSION")),
                        );
                        obj.insert("platform".into(), crate::win32::platform_descriptor());
                        obj.insert(
                            "protocol_version".into(),
                            serde_json::json!(crate::protocol::PROTOCOL_VERSION),
                        );
                        obj.insert(
                            "supported_protocol_versions".into(),
                            serde_json::json!([
                                crate::protocol::LEGACY_PROTOCOL_VERSION,
                                crate::protocol::PROTOCOL_VERSION
                            ]),
                        );
                        obj.insert(
                            "capabilities".into(),
                            serde_json::json!({
                                "dynamic_configure": true,
                                "hydrate_history": true,
                                "worm_fork_rewind": true,
                                "rich_telemetry": true,
                                "host_tool_bridge": true,
                                "runtime_permission_mode": true,
                                "host_tool_hooks": true,
                                "host_staged_attachments": true,
                                "unified_reasoning_events": true,
                                "subagent_lifecycle": true,
                                "background_tasks": true,
                                "explicit_compact": true,
                                "slim_events": true,
                                "multi_session_router": true,
                                "usage_ledger_pi_v3": true,
                                "raisin_usage_native": crate::slab::usage_ffi::is_native_ffi_active(),
                                "windows_native": true,
                            }),
                        );
                    }
                    println!(
                        "{}",
                        serde_json::to_string(&val)
                            .map_err(|error| ZenpiError::Message(error.to_string()))?
                    );
                } else {
                    print_config_status(&report);
                }
                if report.is_ready() {
                    Ok(())
                } else {
                    Err(ZenpiError::arguments(
                        "provider configuration is not ready; run `zenpi config import-codex` or set ZENPI_BASE_URL, ZENPI_API_KEY, and ZENPI_MODEL",
                    ))
                }
            }
            CliCommand::ConfigList => {
                let paths = crate::config::ConfigPaths::discover()?;
                let profiles = crate::config::list_profiles(&paths)?;
                if options.json {
                    println!(
                        "{}",
                        serde_json::to_string(&profiles)
                            .map_err(|error| ZenpiError::Message(error.to_string()))?
                    );
                } else if profiles.is_empty() {
                    println!(
                        "no named profiles (legacy default configuration may still be active)"
                    );
                } else {
                    for profile in profiles {
                        println!(
                            "{}{} provider={} model={} base_url={} wire_api={} api_key={}",
                            if profile.active { "* " } else { "  " },
                            profile.name,
                            display_option(profile.provider.as_deref()),
                            display_option(profile.model.as_deref()),
                            display_option(profile.base_url.as_deref()),
                            display_option(profile.wire_api.as_deref()),
                            if profile.api_key_present {
                                "present"
                            } else {
                                "missing"
                            },
                        );
                    }
                }
                Ok(())
            }
            CliCommand::ConfigUse => {
                let paths = crate::config::ConfigPaths::discover()?;
                let profile = options
                    .command_value
                    .as_deref()
                    .ok_or_else(|| ZenpiError::arguments("config use requires a profile name"))?;
                let changed = crate::config::use_profile(&paths, profile)?;
                println!("profile={profile} changed={changed}");
                Ok(())
            }
            CliCommand::PairRevoke => {
                let paths = crate::config::ConfigPaths::discover()?;
                let Some(profile) = options.command_value.as_deref() else {
                    // The legacy root key is not owned by any profile.
                    let changed = crate::config::revoke(&paths, None)?;
                    println!("revoked={changed} local_revoked=true remote_revoked=false");
                    return Ok(());
                };
                match crate::config::profile_credential(&paths, profile)? {
                    Some(_) => {
                        let receipt = crate::config::revoke_credential(&paths, profile)?;
                        if options.json {
                            println!(
                                "{}",
                                serde_json::to_string(&receipt)
                                    .map_err(|error| ZenpiError::Message(error.to_string()))?
                            );
                        } else {
                            // The scope is what --yes confirmed, so it is shown
                            // rather than summarised as a count.
                            eprintln!(
                                "revoking credential {} affects profiles: {}",
                                receipt.credential_id,
                                receipt.profiles.join(", ")
                            );
                            println!(
                                "credential={} local_revoked={} remote_revoked={} profiles={}",
                                receipt.credential_id,
                                receipt.local_revoked,
                                receipt.remote_revoked,
                                receipt.profiles.join(",")
                            );
                        }
                        // Unbinding the profiles is deliberately not part of
                        // this command; the binding is how the operator sees
                        // why the connection stopped working.
                        Ok(())
                    }
                    None => {
                        let changed = crate::config::revoke(&paths, Some(profile))?;
                        println!("revoked={changed} local_revoked=true remote_revoked=false");
                        Ok(())
                    }
                }
            }
            CliCommand::SessionList => {
                let paths = crate::config::ConfigPaths::discover()?;
                let sessions = crate::session::list_sessions_with_fallback(
                    &paths.sessions,
                    paths.root.join("session.jsonl"),
                )?;
                if options.json {
                    println!(
                        "{}",
                        serde_json::to_string(&sessions)
                            .map_err(|error| ZenpiError::Message(error.to_string()))?
                    );
                } else if sessions.is_empty() {
                    println!("no sessions");
                } else {
                    for session in sessions {
                        print_session_summary(&session);
                    }
                }
                Ok(())
            }
            CliCommand::SessionInspect => {
                let path = options
                    .command_value
                    .as_deref()
                    .ok_or_else(|| ZenpiError::arguments("session inspect requires PATH"))?;
                let session = crate::session::inspect_session(path)?;
                if options.json {
                    println!(
                        "{}",
                        serde_json::to_string(&session)
                            .map_err(|error| ZenpiError::Message(error.to_string()))?
                    );
                } else {
                    print_session_summary(&session.summary);
                    for turn in &session.turns {
                        println!("{:?}\t{}\t{}", turn.role, turn.id, turn.content);
                    }
                }
                Ok(())
            }
            CliCommand::SessionFork => {
                let (source, destination) = command_source_destination(&options)?;
                let source = SessionStore::open(source)?;
                let fork = source.fork_to(destination)?;
                print_session_summary(&fork.summary());
                Ok(())
            }
            CliCommand::SessionExport => {
                let (source, destination) = command_source_destination(&options)?;
                SessionStore::open(source)?.export_to(destination)?;
                println!("exported={destination}");
                Ok(())
            }
            CliCommand::SessionImport => {
                let (source, destination) = command_source_destination(&options)?;
                let imported = crate::session::import_session(source, destination)?;
                print_session_summary(&imported.summary());
                Ok(())
            }
            CliCommand::SessionGc => {
                let paths = crate::config::ConfigPaths::discover()?;
                let removed = crate::session::garbage_collect_sessions(
                    &paths.sessions,
                    crate::session::GarbageCollectionPolicy {
                        retain_newest: options.retain_newest.unwrap_or_default(),
                        older_than_ms: options
                            .older_than_seconds
                            .unwrap_or_default()
                            .saturating_mul(1_000),
                    },
                    crate::session::unix_time_ms(),
                )?;
                for path in &removed {
                    println!("removed={}", path.display());
                }
                println!("removed_count={}", removed.len());
                Ok(())
            }
            CliCommand::ExtensionList => {
                let paths = crate::config::ConfigPaths::discover()?;
                let catalog = crate::extensions::ExtensionCatalog::load(&paths.extensions)
                    .map_err(|error| ZenpiError::Message(error.to_string()))?;
                if options.json {
                    println!(
                        "{}",
                        serde_json::to_string(catalog.summaries())
                            .map_err(|error| ZenpiError::Message(error.to_string()))?
                    );
                } else if catalog.summaries().is_empty() {
                    println!("no extensions");
                } else {
                    for extension in catalog.summaries() {
                        println!(
                            "{} {} disabled={} compatible={} tools={}",
                            extension.name,
                            extension.version,
                            extension.disabled,
                            extension.compatible,
                            extension.tools.join(","),
                        );
                    }
                }
                Ok(())
            }
            CliCommand::ExtensionInstall | CliCommand::ExtensionUpgrade => {
                let paths = crate::config::ConfigPaths::discover()?;
                let source =
                    PathBuf::from(options.command_value.as_deref().ok_or_else(|| {
                        ZenpiError::arguments("extension source path is required")
                    })?);
                let summary = if command == CliCommand::ExtensionInstall {
                    crate::extensions::install(&paths.extensions, &source)
                } else {
                    crate::extensions::upgrade(&paths.extensions, &source)
                }
                .map_err(|error| ZenpiError::Message(error.to_string()))?;
                println!("extension={} version={}", summary.name, summary.version);
                Ok(())
            }
            CliCommand::ExtensionRemove => {
                let paths = crate::config::ConfigPaths::discover()?;
                let name = options
                    .command_value
                    .as_deref()
                    .ok_or_else(|| ZenpiError::arguments("extension name is required"))?;
                let changed = crate::extensions::remove(&paths.extensions, name)
                    .map_err(|error| ZenpiError::Message(error.to_string()))?;
                println!("removed={changed}");
                Ok(())
            }
            CliCommand::ExtensionDisable | CliCommand::ExtensionEnable => {
                let paths = crate::config::ConfigPaths::discover()?;
                let name = options
                    .command_value
                    .as_deref()
                    .ok_or_else(|| ZenpiError::arguments("extension name is required"))?;
                let disabled = command == CliCommand::ExtensionDisable;
                let changed = crate::extensions::set_disabled(&paths.extensions, name, disabled)
                    .map_err(|error| ZenpiError::Message(error.to_string()))?;
                println!("disabled={disabled} changed={changed}");
                Ok(())
            }
        };
    }
    // A first run with no usable connection is handled before the host starts:
    // the interactive host offers login, connection selection, or exit instead
    // of building an agent that cannot serve anything.  Headless keeps its
    // fail-closed behaviour (`stable error and exit status`), and anything that
    // is merely broken still propagates as itself rather than as "not logged
    // in".
    // The dev-fixture echo backend needs no connection, so it skips the gate.
    // Apply `default_mode = "tui" | "solo"` from config.toml when the user did
    // not pass an explicit CLI mode flag (`--tui`, `--solo`, `--headless`, `--mode`).
    if !options.mode_explicit
        && let Ok(paths) = crate::config::ConfigPaths::discover()
        && let Ok(cfg) = crate::config::load_config(&paths)
        && cfg.default_mode.as_deref() == Some("solo")
    {
        options.mode = RunMode::Solo;
    }
    // Fail-closed TTY guard for `--solo` BEFORE auth bootstrap or session creation.
    if options.mode == RunMode::Solo {
        use std::io::IsTerminal;
        crate::tui::validate_inline_tty(
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
        )
        .map_err(|err| ZenpiError::arguments(err.to_string()))?;
    }
    if matches!(options.mode, RunMode::Tui | RunMode::Solo)
        && !(options.backend_explicit && options.backend == "echo")
    {
        let paths = crate::config::ConfigPaths::discover()?;
        if let crate::tui::bootstrap::AuthGate::NeedsAuth(reason) =
            crate::tui::bootstrap::auth_gate(&paths, options.profile.as_deref())?
        {
            match crate::tui::bootstrap::run_auth_bootstrap(
                &paths,
                options.profile.as_deref(),
                &reason,
            )? {
                crate::tui::bootstrap::BootstrapOutcome::Ready => {}
                crate::tui::bootstrap::BootstrapOutcome::Exited => return Ok(()),
            }
        }
    }
    let headless = options.mode == RunMode::Headless;
    let result = run_host(options);
    if headless
        && let Err(error) = &result
        && session_locked(error)
    {
        // A headless client reads stdout, not stderr: give it the stable
        // code before the process exits non-zero.
        crate::headless::write_startup_error("session_locked", &error.to_string());
    }
    result
}

/// Whether startup failed because another live process owns the session.
fn session_locked(error: &ZenpiError) -> bool {
    matches!(
        error,
        ZenpiError::Session(crate::session::SessionError::Locked)
            | ZenpiError::Agent(AgentError::Session(crate::session::SessionError::Locked))
    )
}

/// Removes the `--no-session` journal directory when the host returns.
struct EphemeralSessionDir(Option<PathBuf>);

impl EphemeralSessionDir {
    fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or(Path::new("."))
    }
}

impl Drop for EphemeralSessionDir {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

fn tempfile_dir_for_no_session(enabled: bool) -> Result<EphemeralSessionDir, ZenpiError> {
    if !enabled {
        return Ok(EphemeralSessionDir(None));
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let dir = env::temp_dir().join(format!("zenpi-ephemeral-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(EphemeralSessionDir(Some(dir)))
}

fn run_host(options: CliOptions) -> Result<(), ZenpiError> {
    // ZE-214: `--tools a,b` scopes every owner this process prepares.
    crate::tools::set_builtin_allowlist(options.tools.clone());
    // `--no-session` journals live in a private temp dir removed on exit.
    let ephemeral = tempfile_dir_for_no_session(options.no_session)?;
    // `-s NAME|ID` resolves against the cached zenpi sessions; `--session PATH`
    // keeps its literal path semantics.
    let session_path = match options.session_ref.as_deref() {
        Some(reference) => {
            let paths = crate::config::ConfigPaths::discover()?;
            crate::session::resolve_session_reference(reference, &paths.sessions).ok_or_else(
                || {
                    ZenpiError::arguments(format!(
                        "no cached zenpi session named or identified by `{reference}`; use --session PATH to open a journal"
                    ))
                },
            )?
        }
        None if options.session_explicit => options.session.clone(),
        None if options.no_session => ephemeral.path().join("session.jsonl"),
        None => {
            // ZE-236 (pi semantics): a fresh session per launch, kept per cwd;
            // `-c` reopens the newest one recorded for this cwd.
            let paths = crate::config::ConfigPaths::discover()?;
            let cwd = env::current_dir()?;
            let continued = options
                .continue_last
                .then(|| crate::session::latest_session_for_cwd(&paths.sessions, &cwd))
                .flatten();
            match continued {
                Some(path) => path,
                None => {
                    std::fs::create_dir_all(&paths.sessions)?;
                    crate::session::new_session_path(&paths.sessions)
                }
            }
        }
    };
    let backend = make_backend(&options)?;
    let session = SessionStore::open(&session_path)?;
    let mut agent = Agent::new(session, backend);
    // `[compaction]` from the user/project config; pi defaults otherwise.
    let cwd = env::current_dir()?;
    let workspace_cfg = crate::config::ConfigPaths::discover()
        .and_then(|paths| crate::config::load_workspace_config(&paths, Some(&cwd)))
        .ok();
    if let Some(settings) = workspace_cfg.as_ref().and_then(|config| config.compaction) {
        agent.set_compaction_settings(settings);
    }
    let usage_cfg = workspace_cfg
        .as_ref()
        .and_then(|config| config.usage_ledger.as_deref());
    agent.set_usage_ledger(crate::usage_ledger::UsageLedger::from_env_and_config(
        usage_cfg,
        options.no_usage_ledger,
    ));
    agent.project_overrides = crate::config::ConfigOverrides {
        profile: options.profile.clone(),
        backend: options.backend_explicit.then(|| options.backend.clone()),
        model: options.model.clone(),
        ..crate::config::ConfigOverrides::default()
    };
    let _ = agent.acknowledge_recovery()?;
    // Advertise the scoped builtin set (ZE-214: `dag_*` only for DAG workers or
    // explicit opt-in, `websearch` only with a key, `--tools` allow-list). Side
    // effects still cannot run until the approval policy grants the call.
    let workspace = env::current_dir()?;
    let tools = if options.mode == RunMode::Solo {
        let mut selection = crate::tools::BuiltinSelection::from_environment();
        selection.dag = true;
        selection.session_mail = true;
        crate::tools::ToolRegistry::with_builtin_selection(&selection)
    } else {
        crate::tools::ToolRegistry::with_default_builtins()
    }
    .map_err(|error| ZenpiError::Message(format!("tool registry: {error}")))?;
    let paths = crate::config::ConfigPaths::discover()?;
    let mut tool_context = crate::tools::ToolContext::new(workspace)
        .map_err(|error| ZenpiError::Message(format!("tool workspace: {error}")))?;
    if options.mode == RunMode::Solo {
        tool_context = tool_context.with_default_dag_node("main");
    }
    agent.set_tools_with_resources(
        tools,
        tool_context,
        crate::tools::SideEffectPolicy::all_builtins(),
    )?;
    let approval_mode = if options.auto {
        // ZS1-180: --auto turns every approval into an immediate allow while
        // keeping the tool policy, blueprint gates and audit events intact.
        // Child subagents still default to `ChildApprovalPolicy::Inherit`
        // unless `ZENPI_DAG_CHILD_APPROVAL=authorized_auto` is explicitly set.
        crate::approval::ApprovalMode::Never
    } else {
        match options.mode {
            RunMode::Headless => crate::approval::ApprovalMode::Always,
            RunMode::Tui | RunMode::Solo => crate::approval::ApprovalMode::ReadOnly,
        }
    };
    let _ = agent.set_approval_policy(crate::approval::ApprovalPolicy {
        mode: approval_mode,
        ..crate::approval::ApprovalPolicy::default()
    });
    if options.auto {
        // Record the explicit choice so `ProjectOwnerPool` arms every project
        // owner it prepares; the mode alone never propagates.
        agent.enable_auto_approve();
    }
    agent.set_max_tool_iterations(options.max_tool_iterations);
    agent.restore_resources(default_resource_paths(&paths, &env::current_dir()?), || {
        false
    })?;
    agent.configure_extensions(&paths.extensions, || false)?;
    if let Some(model) = options.model {
        agent.set_model(Some(model))?;
    } else {
        agent.restore_model_selection()?;
    }
    match options.mode {
        RunMode::Headless => {
            let mut headless =
                crate::headless::HeadlessOptions::from_env().map_err(ZenpiError::arguments)?;
            if let Some(seconds) = options.eof_drain_secs {
                headless.eof_drain = Duration::from_secs(seconds);
            }
            if options.slim_events {
                headless.event_format = crate::headless::slim::EventFormat::Slim;
            }
            if let Some(cap) = options.max_resident_sessions {
                headless.max_resident_sessions = cap;
            }
            // ZE-242: SIGTERM is observed by the host loop as `shutdown`.
            crate::headless::install_termination_handler()?;
            // The host reports its own `session_locked` frame on stdout, so
            // its errors stay messages and are not reported twice.
            crate::headless::run_stdio_owned_with(agent, headless)
                .map_err(|error| ZenpiError::Message(error.to_string()))
        }
        RunMode::Solo => crate::tui::solo::run_solo(agent, crate::tui::solo::SoloConfig::default()),
        RunMode::Tui => crate::tui::run_async_with_profile(agent, options.profile),
    }
}
