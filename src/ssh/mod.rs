//! Hardened SSH transport, `~/.ssh/config` parser, fail-closed `known_hosts`
//! verification, remote PTY/headless command bridges, and SFTP reader.
//!
//! Strictly wraps system OpenSSH (`ssh`, `sftp`, `ssh-keyscan`) with argv-only
//! execution, zero shell interpolation, zero disabled host-key checking, and
//! zero inline credential persistence or logging.
#![forbid(unsafe_code)]

pub mod fleet;
pub mod known_hosts;
pub mod reconnect;
pub mod recovery;
pub mod transport;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

pub use known_hosts::{
    HostKeyVerification, HostPattern, KnownHostEntry, KnownHostMarker, KnownHostsError,
    KnownHostsFile, format_host_token, parse_known_hosts, record_tofu_entry, sha256_fingerprint,
    verify_host_key,
};
pub use transport::{
    CommandRequest, CommandResponse, PresentedHostKey, RemoteHeadlessLaunch, RemoteSessionTarget,
    SftpEntry, SshInvocationOptions, SshRunner, SshTransport, SystemSshRunner,
    build_host_key_fetch_request, build_remote_headless_argv, build_remote_headless_launch,
    build_remote_pty_argv, build_remote_resume_request, build_sftp_argv, build_ssh_argv,
};

pub const DEFAULT_SSH_PORT: u16 = 22;
pub const DEFAULT_SERVER_ALIVE_INTERVAL: u32 = 10;
pub const DEFAULT_SERVER_ALIVE_COUNT_MAX: u32 = 3;
pub const DEFAULT_CONNECT_TIMEOUT: u32 = 10;
pub const MAX_PROXY_JUMP_HOPS: usize = 8;
pub const MAX_CONFIG_INCLUDE_DEPTH: usize = 8;
pub const MAX_CONFIG_BYTES: usize = 1024 * 1024;
pub const MAX_INCLUDE_FILES: usize = 128;
pub const MAX_SFTP_READ_BYTES: usize = 1024 * 1024;
pub const MAX_SFTP_ENTRIES: usize = 4096;
pub const MAX_SSH_WORD_BYTES: usize = 512;
pub const MAX_PATH_BYTES: usize = 4096;

/// Errors produced while parsing or loading OpenSSH client configuration.
#[derive(Debug, Error)]
pub enum SshConfigError {
    #[error("ssh config exceeds maximum include depth ({MAX_CONFIG_INCLUDE_DEPTH})")]
    IncludeDepthExceeded,
    #[error("ssh config include cycle detected at `{0}`")]
    IncludeCycle(PathBuf),
    #[error("ssh config exceeded maximum included file count ({MAX_INCLUDE_FILES})")]
    TooManyIncludes,
    #[error("ssh config file `{path}` exceeded {MAX_CONFIG_BYTES} bytes")]
    FileTooLarge { path: PathBuf },
    #[error("invalid ssh config value for `{key}` on line {line}: {reason}")]
    InvalidValue {
        key: String,
        line: usize,
        reason: String,
    },
    #[error("i/o error reading ssh config `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// One parsed `Host` stanza from `~/.ssh/config`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SshHostEntry {
    pub patterns: Vec<String>,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_files: Vec<PathBuf>,
    pub proxy_jump: Option<String>,
    /// Parsed conservatively; the transport always enforces `ForwardAgent=no`.
    pub forward_agent: Option<bool>,
    pub server_alive_interval: Option<u32>,
    pub server_alive_count_max: Option<u32>,
    pub connect_timeout: Option<u32>,
    pub user_known_hosts_file: Option<PathBuf>,
}

/// Parsed OpenSSH client config containing ordered `Host` stanzas.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SshConfig {
    pub entries: Vec<SshHostEntry>,
}

/// Concrete host connection settings produced by applying matching `Host` stanzas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHost {
    pub alias: String,
    pub hostname: String,
    pub user: Option<String>,
    pub port: u16,
    pub identity_files: Vec<PathBuf>,
    pub proxy_jump: Option<String>,
    pub forward_agent: bool,
    pub server_alive_interval: u32,
    pub server_alive_count_max: u32,
    pub connect_timeout: u32,
    pub user_known_hosts_file: Option<PathBuf>,
}

impl SshConfig {
    /// Parse an in-memory OpenSSH config snippet without following `Include` directives.
    pub fn parse(input: &str) -> Result<Self, SshConfigError> {
        let (mut config, mut current, mut state) = (Self::default(), None, LoadState::default());
        parse_config_lines(input, None, 0, &mut config, &mut current, &mut state)?;
        Ok(config)
    }

    /// Load an OpenSSH config file from disk, expanding `Include` directives with bounds and cycle checks.
    pub fn load(path: &Path) -> Result<Self, SshConfigError> {
        let (mut config, mut current, mut state) = (Self::default(), None, LoadState::default());
        load_config_file(path, 0, &mut config, &mut current, &mut state)?;
        Ok(config)
    }

    /// Resolve a host alias using OpenSSH first-match-wins semantics.
    pub fn resolve(&self, alias: &str) -> ResolvedHost {
        let (mut hostname, mut user, mut port, mut proxy_jump) = (None, None, None, None);
        let (mut sai, mut sacm, mut timeout, mut kh) = (None, None, None, None);
        let mut identity_files = Vec::new();
        for entry in self
            .entries
            .iter()
            .filter(|e| host_patterns_match(&e.patterns, alias))
        {
            hostname = hostname.or_else(|| entry.hostname.clone());
            user = user.or_else(|| entry.user.clone());
            port = port.or(entry.port);
            identity_files.extend(entry.identity_files.iter().cloned());
            proxy_jump = proxy_jump.or_else(|| entry.proxy_jump.clone());
            sai = sai.or(entry.server_alive_interval);
            sacm = sacm.or(entry.server_alive_count_max);
            timeout = timeout.or(entry.connect_timeout);
            kh = kh.or_else(|| entry.user_known_hosts_file.clone());
        }
        ResolvedHost {
            alias: alias.to_owned(),
            hostname: hostname.unwrap_or_else(|| alias.to_owned()),
            user,
            port: port.unwrap_or(DEFAULT_SSH_PORT),
            identity_files,
            proxy_jump,
            forward_agent: false,
            server_alive_interval: sai.unwrap_or(DEFAULT_SERVER_ALIVE_INTERVAL),
            server_alive_count_max: sacm.unwrap_or(DEFAULT_SERVER_ALIVE_COUNT_MAX),
            connect_timeout: timeout.unwrap_or(DEFAULT_CONNECT_TIMEOUT),
            user_known_hosts_file: kh,
        }
    }

    /// Return concrete non-wildcard `Host` aliases declared in this config.
    pub fn aliases(&self) -> Vec<String> {
        self.entries
            .iter()
            .flat_map(|e| &e.patterns)
            .filter(|p| !p.starts_with('!') && !p.contains(['*', '?']) && ssh_word_safe(p))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Resolve `host` together with its ordered `ProxyJump` hop chain `[jump_0, ..., final_host]`.
    pub fn resolve_jump_chain(&self, host: &ResolvedHost) -> Result<Vec<ResolvedHost>, String> {
        let mut chain = Vec::new();
        let mut active = BTreeSet::from([host.alias.to_ascii_lowercase()]);
        if let Some(spec) = &host.proxy_jump {
            self.expand_proxy_jump_spec(spec, &mut active, &mut chain)?;
        }
        let mut final_host = host.clone();
        final_host.forward_agent = false;
        final_host.proxy_jump = format_jump_prefix(&chain);
        chain.push(final_host);
        Ok(chain)
    }

    fn expand_proxy_jump_spec(
        &self,
        spec: &str,
        active: &mut BTreeSet<String>,
        chain: &mut Vec<ResolvedHost>,
    ) -> Result<(), String> {
        for hop in parse_proxy_jump_hops(spec)? {
            let key = hop.host.to_ascii_lowercase();
            if !active.insert(key.clone()) {
                return Err(format!("ProxyJump cycle detected at `{}`", hop.host));
            }
            let mut resolved = self.resolve(&hop.host);
            if let Some(user) = hop.user {
                resolved.user = Some(user);
            }
            if let Some(port) = hop.port {
                resolved.port = port;
            }
            resolved.forward_agent = false;
            if let Some(nested) = resolved.proxy_jump.take() {
                self.expand_proxy_jump_spec(&nested, active, chain)?;
            }
            active.remove(&key);
            if chain.len() >= MAX_PROXY_JUMP_HOPS {
                return Err(format!(
                    "ProxyJump exceeds maximum hop count ({MAX_PROXY_JUMP_HOPS})"
                ));
            }
            resolved.proxy_jump = format_jump_prefix(chain);
            chain.push(resolved);
        }
        Ok(())
    }
}

/// One parsed hop from an OpenSSH `ProxyJump` specification (`[user@]host[:port]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyJumpHop {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

impl ProxyJumpHop {
    /// Format as a canonical OpenSSH `-J` hop token (`[user@]host[:port]`).
    pub fn format_canonical(&self) -> String {
        let host_fmt = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let port_fmt = self
            .port
            .filter(|&p| p != DEFAULT_SSH_PORT)
            .map_or_else(String::new, |p| format!(":{p}"));
        match &self.user {
            Some(user) => format!("{user}@{host_fmt}{port_fmt}"),
            None => format!("{host_fmt}{port_fmt}"),
        }
    }
}

/// Parse and validate an OpenSSH `ProxyJump` comma-separated hop list.
pub fn parse_proxy_jump_hops(spec: &str) -> Result<Vec<ProxyJumpHop>, String> {
    if spec.eq_ignore_ascii_case("none") {
        return Ok(Vec::new());
    }
    if !ssh_word_safe(spec) {
        return Err(format!("unsafe ProxyJump value `{spec}`"));
    }
    let mut hops = Vec::new();
    for raw_hop in spec.split(',') {
        if raw_hop.is_empty() {
            return Err("ProxyJump contains an empty hop".to_owned());
        }
        if hops.len() >= MAX_PROXY_JUMP_HOPS {
            return Err(format!(
                "ProxyJump exceeds maximum hop count ({MAX_PROXY_JUMP_HOPS})"
            ));
        }
        let (user, host_port) = match raw_hop.split_once('@') {
            Some((u, rest)) => {
                validate_user(u)?;
                (Some(u.to_owned()), rest)
            }
            None => (None, raw_hop),
        };
        let (host, port) = if let Some(rest) = host_port.strip_prefix('[') {
            let (host, after) = rest
                .split_once(']')
                .ok_or_else(|| format!("unterminated IPv6 hop `{raw_hop}`"))?;
            let port = (!after.is_empty())
                .then(|| {
                    after
                        .strip_prefix(':')
                        .ok_or_else(|| format!("invalid ProxyJump hop `{raw_hop}`"))
                        .and_then(parse_nonzero_port)
                })
                .transpose()?;
            (host, port)
        } else if let Some((host, p)) = host_port.rsplit_once(':') {
            (host, Some(parse_nonzero_port(p)?))
        } else {
            (host_port, None)
        };
        validate_host(host)?;
        hops.push(ProxyJumpHop {
            user,
            host: host.to_owned(),
            port,
        });
    }
    Ok(hops)
}

fn format_jump_prefix(hops: &[ResolvedHost]) -> Option<String> {
    (!hops.is_empty()).then(|| {
        hops.iter()
            .map(|h| {
                ProxyJumpHop {
                    user: h.user.clone(),
                    host: h.hostname.clone(),
                    port: (h.port != DEFAULT_SSH_PORT).then_some(h.port),
                }
                .format_canonical()
            })
            .collect::<Vec<_>>()
            .join(",")
    })
}

pub fn parse_ssh_config(input: &str) -> Result<SshConfig, SshConfigError> {
    SshConfig::parse(input)
}

pub fn load_ssh_config(path: &Path) -> Result<SshConfig, SshConfigError> {
    SshConfig::load(path)
}

pub fn resolve_host(config: &SshConfig, alias: &str) -> ResolvedHost {
    config.resolve(alias)
}

/// Returns `true` when `value` is a safe SSH CLI operand free of option
/// injection (leading `-`), whitespace, control characters, and oversize lengths.
pub fn ssh_word_safe(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_SSH_WORD_BYTES
        && !value.starts_with('-')
        && !value.chars().any(char::is_whitespace)
        && !value.chars().any(char::is_control)
}

fn validate_token(value: &str, kind: &str, extra: &[char]) -> Result<(), String> {
    if !ssh_word_safe(value) {
        return Err(format!("unsafe ssh {kind} `{value}`"));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
    {
        return Err(format!("{kind} `{value}` contains disallowed characters"));
    }
    Ok(())
}

pub(crate) fn validate_host(host: &str) -> Result<(), String> {
    validate_token(host, "host", &['.', '_', ':', '[', ']', '-'])
}

pub(crate) fn validate_user(user: &str) -> Result<(), String> {
    validate_token(user, "user", &['.', '_', '-'])
}

pub(crate) fn validate_proxy_jump(spec: &str) -> Result<(), String> {
    parse_proxy_jump_hops(spec).map(|_| ())
}

pub(crate) fn validate_local_path(path: &Path) -> Result<(), String> {
    let raw = path.to_string_lossy();
    if raw.is_empty()
        || raw.len() > MAX_PATH_BYTES
        || raw.starts_with('-')
        || raw.chars().any(char::is_control)
        || raw.chars().any(char::is_whitespace)
    {
        return Err("unsafe local path operand".to_owned());
    }
    Ok(())
}

fn parse_nonzero_port(raw: &str) -> Result<u16, String> {
    let port = raw
        .parse::<u16>()
        .map_err(|_| format!("invalid port `{raw}`"))?;
    if port == 0 {
        return Err("port must be between 1 and 65535".to_owned());
    }
    Ok(port)
}

#[derive(Default)]
struct LoadState {
    active_stack: BTreeSet<PathBuf>,
    included_files: usize,
}

fn load_config_file(
    path: &Path,
    depth: usize,
    config: &mut SshConfig,
    current: &mut Option<usize>,
    state: &mut LoadState,
) -> Result<(), SshConfigError> {
    use std::io::Read;
    if depth > MAX_CONFIG_INCLUDE_DEPTH {
        return Err(SshConfigError::IncludeDepthExceeded);
    }
    if state.included_files >= MAX_INCLUDE_FILES {
        return Err(SshConfigError::TooManyIncludes);
    }
    let canonical = fs::canonicalize(path).map_err(|source| SshConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !state.active_stack.insert(canonical.clone()) {
        return Err(SshConfigError::IncludeCycle(canonical));
    }
    state.included_files += 1;
    let io_err = |source| SshConfigError::Io {
        path: canonical.clone(),
        source,
    };
    let res = fs::File::open(&canonical)
        .map_err(io_err)
        .and_then(|f| {
            let mut bytes = Vec::new();
            f.take((MAX_CONFIG_BYTES as u64).saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(io_err)?;
            if bytes.len() > MAX_CONFIG_BYTES {
                return Err(SshConfigError::FileTooLarge {
                    path: canonical.clone(),
                });
            }
            String::from_utf8(bytes)
                .map_err(|e| io_err(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))
        })
        .and_then(|text| {
            parse_config_lines(&text, Some(&canonical), depth, config, current, state)
        });
    state.active_stack.remove(&canonical);
    res
}

fn parse_config_lines(
    input: &str,
    source_path: Option<&Path>,
    depth: usize,
    config: &mut SshConfig,
    current: &mut Option<usize>,
    state: &mut LoadState,
) -> Result<(), SshConfigError> {
    let base_dir = source_path.and_then(Path::parent);
    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_comment(raw_line).trim();
        let Some((key, rest)) = (!line.is_empty()).then(|| split_directive(line)).flatten() else {
            continue;
        };
        let key_lower = key.to_ascii_lowercase();
        let args = split_args(rest);
        match key_lower.as_str() {
            "host" => {
                if args.is_empty() {
                    return Err(SshConfigError::InvalidValue {
                        key,
                        line: line_no,
                        reason: "expected at least one host pattern".to_owned(),
                    });
                }
                config.entries.push(SshHostEntry {
                    patterns: args,
                    ..Default::default()
                });
                *current = Some(config.entries.len() - 1);
            }
            "match" => *current = None,
            "include" => {
                if depth >= MAX_CONFIG_INCLUDE_DEPTH {
                    return Err(SshConfigError::IncludeDepthExceeded);
                }
                if let Some(dir) = base_dir {
                    for pattern in args {
                        for inc in expand_include_pattern(&pattern, dir)? {
                            load_config_file(&inc, depth + 1, config, current, state)?;
                        }
                    }
                }
            }
            k if matches!(
                k,
                "hostname"
                    | "user"
                    | "port"
                    | "identityfile"
                    | "proxyjump"
                    | "forwardagent"
                    | "serveraliveinterval"
                    | "serveralivecountmax"
                    | "connecttimeout"
                    | "userknownhostsfile"
            ) =>
            {
                let entry_idx = *current.get_or_insert_with(|| {
                    config.entries.push(SshHostEntry {
                        patterns: vec!["*".to_owned()],
                        ..Default::default()
                    });
                    config.entries.len() - 1
                });
                let value = args.first().ok_or_else(|| SshConfigError::InvalidValue {
                    key: key.clone(),
                    line: line_no,
                    reason: "missing value".to_owned(),
                })?;
                apply_directive(&mut config.entries[entry_idx], k, &key, value, line_no)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn apply_directive(
    entry: &mut SshHostEntry,
    key_lower: &str,
    key_raw: &str,
    value: &str,
    line: usize,
) -> Result<(), SshConfigError> {
    let inv = |reason: String| SshConfigError::InvalidValue {
        key: key_raw.to_owned(),
        line,
        reason,
    };
    let parse_u32 = || {
        value
            .parse::<u32>()
            .map_err(|_| inv(format!("invalid integer `{value}`")))
    };
    match key_lower {
        "hostname" if entry.hostname.is_none() => {
            validate_host(value).map_err(inv)?;
            entry.hostname = Some(value.to_owned());
        }
        "user" if entry.user.is_none() => {
            validate_user(value).map_err(inv)?;
            entry.user = Some(value.to_owned());
        }
        "port" if entry.port.is_none() => {
            entry.port = Some(parse_nonzero_port(value).map_err(inv)?)
        }
        "identityfile" => {
            let path = expand_tilde(value);
            validate_local_path(&path).map_err(inv)?;
            entry.identity_files.push(path);
        }
        "proxyjump" if entry.proxy_jump.is_none() => {
            validate_proxy_jump(value).map_err(inv)?;
            entry.proxy_jump = (!value.eq_ignore_ascii_case("none")).then(|| value.to_owned());
        }
        "forwardagent" if entry.forward_agent.is_none() => {
            entry.forward_agent = Some(parse_ssh_bool(value).map_err(inv)?);
        }
        "serveraliveinterval" if entry.server_alive_interval.is_none() => {
            entry.server_alive_interval = Some(parse_u32()?);
        }
        "serveralivecountmax" if entry.server_alive_count_max.is_none() => {
            entry.server_alive_count_max = Some(parse_u32()?);
        }
        "connecttimeout" if entry.connect_timeout.is_none() => {
            entry.connect_timeout = Some(parse_u32()?);
        }
        "userknownhostsfile" if entry.user_known_hosts_file.is_none() => {
            let path = expand_tilde(value);
            validate_local_path(&path).map_err(inv)?;
            entry.user_known_hosts_file = Some(path);
        }
        _ => {}
    }
    Ok(())
}

fn parse_ssh_bool(value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "yes" | "true" => Ok(true),
        "no" | "false" => Ok(false),
        _ => Err(format!("expected yes/no, got `{value}`")),
    }
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch == '#' && !in_quotes {
            return &line[..idx];
        }
    }
    line
}

fn split_directive(line: &str) -> Option<(String, &str)> {
    let boundary = line
        .find(|c: char| c.is_whitespace() || c == '=')
        .unwrap_or(line.len());
    (boundary > 0).then(|| {
        let rest = line[boundary..]
            .trim_start_matches(|c: char| c.is_whitespace() || c == '=')
            .trim();
        (line[..boundary].to_owned(), rest)
    })
}

fn split_args(input: &str) -> Vec<String> {
    let (mut args, mut current, mut in_quotes, mut started) =
        (Vec::new(), String::new(), false, false);
    for ch in input.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            started = true;
        } else if ch.is_whitespace() && !in_quotes {
            if started {
                args.push(std::mem::take(&mut current));
                started = false;
            }
        } else {
            current.push(ch);
            started = true;
        }
    }
    if started {
        args.push(current);
    }
    args
}

pub(crate) fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        if raw == "~" {
            return PathBuf::from(home);
        }
        if let Some(rest) = raw.strip_prefix("~/") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(raw)
}

fn expand_include_pattern(pattern: &str, base_dir: &Path) -> Result<Vec<PathBuf>, SshConfigError> {
    use std::path::Component;
    let expanded = expand_tilde(pattern);
    let full = if expanded.is_absolute() {
        expanded
    } else {
        base_dir.join(expanded)
    };
    if !full.to_string_lossy().contains(['*', '?']) {
        return Ok(full.is_file().then_some(full).into_iter().collect());
    }
    let (mut current_paths, mut segments) = (Vec::new(), Vec::new());
    for comp in full.components() {
        match comp {
            Component::RootDir => current_paths.push(PathBuf::from("/")),
            Component::Prefix(p) => current_paths.push(PathBuf::from(p.as_os_str())),
            Component::CurDir if current_paths.is_empty() => current_paths.push(PathBuf::from(".")),
            Component::CurDir => {}
            Component::ParentDir => segments.push("..".to_owned()),
            Component::Normal(name) => segments.push(name.to_string_lossy().into_owned()),
        }
    }
    if current_paths.is_empty() {
        current_paths.push(base_dir.to_path_buf());
    }
    for seg in segments {
        let has_wild = seg.contains(['*', '?']);
        let mut next_paths = Vec::new();
        for dir in current_paths {
            if !has_wild {
                let candidate = dir.join(&seg);
                if candidate.exists() {
                    next_paths.push(candidate);
                }
                continue;
            }
            if let Ok(entries) = fs::read_dir(&dir) {
                let mut matched: Vec<PathBuf> = entries
                    .flatten()
                    .filter(|e| wildcard_match(&seg, &e.file_name().to_string_lossy(), false))
                    .map(|e| e.path())
                    .collect();
                matched.sort();
                next_paths.extend(matched);
            }
        }
        current_paths = next_paths;
        if current_paths.len() > MAX_INCLUDE_FILES {
            return Err(SshConfigError::TooManyIncludes);
        }
    }
    current_paths.retain(|p| p.is_file());
    current_paths.sort();
    Ok(current_paths)
}

fn host_patterns_match(patterns: &[String], target: &str) -> bool {
    let (mut matched, mut saw_positive) = (false, false);
    for raw in patterns {
        if let Some(neg) = raw.strip_prefix('!') {
            if wildcard_match(neg, target, true) {
                return false;
            }
        } else {
            saw_positive = true;
            matched |= wildcard_match(raw, target, true);
        }
    }
    if saw_positive {
        matched
    } else {
        !patterns.is_empty()
    }
}

/// Linear-time wildcard matcher supporting `*` and `?` with zero backtracking DoS.
pub(crate) fn wildcard_match(pattern: &str, text: &str, case_insensitive: bool) -> bool {
    let to_chars = |s: &str| -> Vec<char> {
        s.chars()
            .map(|c| {
                if case_insensitive {
                    c.to_ascii_lowercase()
                } else {
                    c
                }
            })
            .collect()
    };
    let (pat, txt) = (to_chars(pattern), to_chars(text));
    let (mut pi, mut ti, mut star, mut after_star) = (0usize, 0usize, None, 0usize);

    while ti < txt.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star = Some(pi);
            after_star = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            after_star += 1;
            ti = after_star;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }
    pi == pat.len()
}
