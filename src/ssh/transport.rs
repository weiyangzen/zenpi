//! Hardened argv-only SSH/SFTP command builders, runner abstraction, SFTP
//! directory/file reader, and persistent [`RemoteSessionPort`] manager.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use crate::security::{child_environment, redact_text};
use crate::synergy::btw_contract::{
    BTW_CONTRACT_SCHEMA_VERSION, BtwEvent, BtwExecutionTier, BtwMetrics, BtwReceipt, BtwRequest,
    BtwStatus,
};
use crate::synergy::{
    ConnectionPhase, HostKeyChallenge, HostKeyDecision, RemoteHostSummary, RemoteSessionError,
    RemoteSessionPort, RemoteWorkspaceSpec, SessionRecoverySnapshot,
};

use super::known_hosts::{
    HostKeyVerification, KnownHostsError, read_bounded_known_hosts, record_tofu_entry,
    verify_host_key,
};
use super::{
    DEFAULT_SSH_PORT, MAX_PATH_BYTES, MAX_SFTP_ENTRIES, MAX_SFTP_READ_BYTES, ResolvedHost,
    SshConfig, parse_proxy_jump_hops, ssh_word_safe, validate_host, validate_local_path,
    validate_proxy_jump, validate_user,
};

static EPHEMERAL_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Hardened OpenSSH invocation flags applied uniformly to `ssh` and `sftp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshInvocationOptions {
    /// Enforces `-o BatchMode=yes` unless interactive askpass is explicitly requested.
    pub batch_mode: bool,
    pub known_hosts_path: Option<PathBuf>,
    pub control_path: Option<PathBuf>,
    pub allocate_pty: bool,
}

impl Default for SshInvocationOptions {
    fn default() -> Self {
        Self {
            batch_mode: true,
            known_hosts_path: None,
            control_path: None,
            allocate_pty: false,
        }
    }
}

/// Host key material returned by `ssh-keyscan` or a mock transport runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentedHostKey {
    pub key_type: String,
    pub key_blob: Vec<u8>,
}

/// Structured argv-only command request passed to [`SshRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRequest {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Vec<u8>,
}

/// Bounded command response returned from [`SshRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResponse {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Parsed entry returned by [`SshTransport::list_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SftpEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
}

/// Pluggable execution hook enabling deterministic loopback/mock unit tests.
pub trait SshRunner: Send {
    fn run(&mut self, request: &CommandRequest) -> Result<CommandResponse, RemoteSessionError>;
    fn fetch_host_key(
        &mut self,
        host: &ResolvedHost,
    ) -> Result<PresentedHostKey, RemoteSessionError>;
    fn fetch_host_key_with_known_hosts(
        &mut self,
        host: &ResolvedHost,
        _known_hosts_path: Option<&Path>,
    ) -> Result<PresentedHostKey, RemoteSessionError> {
        self.fetch_host_key(host)
    }
    fn read_sftp_file(
        &mut self,
        sftp_argv: &[String],
        remote_path: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, RemoteSessionError>;
}

/// Real system OpenSSH runner using `env_clear()` + `child_environment()`.
#[derive(Debug, Clone)]
pub struct SystemSshRunner {
    pub ssh_bin: PathBuf,
    pub sftp_bin: PathBuf,
    pub keyscan_bin: PathBuf,
}

impl Default for SystemSshRunner {
    fn default() -> Self {
        Self {
            ssh_bin: PathBuf::from("ssh"),
            sftp_bin: PathBuf::from("sftp"),
            keyscan_bin: PathBuf::from("ssh-keyscan"),
        }
    }
}

impl SystemSshRunner {
    fn resolve_bin(&self, program: &str) -> &Path {
        match program {
            "sftp" => &self.sftp_bin,
            "ssh-keyscan" => &self.keyscan_bin,
            _ => &self.ssh_bin,
        }
    }
}

impl SshRunner for SystemSshRunner {
    fn run(&mut self, request: &CommandRequest) -> Result<CommandResponse, RemoteSessionError> {
        let mut child = Command::new(self.resolve_bin(&request.program))
            .args(&request.args)
            .env_clear()
            .envs(child_environment())
            .stdin(if request.stdin.is_empty() {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| RemoteSessionError::Transport(format!("spawn failed: {err}")))?;

        let stdout_limit = (MAX_SFTP_READ_BYTES as u64).saturating_add(64 * 1024);
        let (stdin_pipe, stdout_pipe, stderr_pipe) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take());

        let (stdin_res, stdout_res, stderr_res) = std::thread::scope(|scope| {
            let stdin_h = stdin_pipe.map(|mut stdin| {
                let data = &request.stdin;
                scope.spawn(move || match stdin.write_all(data) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                    Err(e) => Err(RemoteSessionError::Transport(format!("stdin write: {e}"))),
                })
            });
            let out_h = stdout_pipe.map(|r| scope.spawn(move || read_bounded(r, stdout_limit)));
            let err_h = stderr_pipe.map(|r| scope.spawn(move || read_bounded(r, 64 * 1024)));
            (
                join_scoped(stdin_h, "stdin", ()),
                join_scoped(out_h, "stdout", Vec::new()),
                join_scoped(err_h, "stderr", Vec::new()),
            )
        });

        let status = child
            .wait()
            .map_err(|err| RemoteSessionError::Transport(format!("wait failed: {err}")))?;
        let (stdout, stderr) = (stdout_res?, stderr_res?);
        stdin_res?;
        Ok(CommandResponse {
            exit_code: status.code().unwrap_or(-1),
            stdout,
            stderr,
        })
    }

    fn fetch_host_key(
        &mut self,
        host: &ResolvedHost,
    ) -> Result<PresentedHostKey, RemoteSessionError> {
        self.fetch_host_key_with_known_hosts(host, host.user_known_hosts_file.as_deref())
    }

    fn fetch_host_key_with_known_hosts(
        &mut self,
        host: &ResolvedHost,
        known_hosts_path: Option<&Path>,
    ) -> Result<PresentedHostKey, RemoteSessionError> {
        let req = build_host_key_fetch_request(host, known_hosts_path)?;
        let resp = self.run(&req)?;
        if resp.exit_code != 0 && resp.stdout.is_empty() {
            let err = redact_text(&String::from_utf8_lossy(&resp.stderr), &[]);
            return Err(RemoteSessionError::Transport(format!(
                "ssh-keyscan failed: {}",
                err.trim()
            )));
        }
        parse_keyscan_output(&resp.stdout)
    }

    fn read_sftp_file(
        &mut self,
        sftp_argv: &[String],
        remote_path: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, RemoteSessionError> {
        let cap = max_bytes.min(MAX_SFTP_READ_BYTES);
        let mut temp = EphemeralFile::create("zenpi-sftp-read")?;
        temp.file.take();
        let batch = format!(
            "get {} {}\n",
            sftp_quote(remote_path)?,
            sftp_quote(&temp.path.to_string_lossy())?
        );
        let mut args: Vec<String> = sftp_argv.iter().skip(1).cloned().collect();
        if !args.iter().any(|a| a == "-b") {
            let at = args.iter().position(|a| a == "--").unwrap_or(args.len());
            args.splice(at..at, ["-b".to_owned(), "-".to_owned()]);
        }
        let resp = self.run(&CommandRequest {
            program: "sftp".to_owned(),
            args,
            stdin: batch.into_bytes(),
        })?;
        if resp.exit_code != 0 {
            return Err(classify_ssh_error(&resp.stderr));
        }
        let meta = fs::symlink_metadata(&temp.path)
            .map_err(|e| RemoteSessionError::Transport(format!("stat sftp temp: {e}")))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(RemoteSessionError::Transport(
                "sftp temp path is not a regular file".to_owned(),
            ));
        }
        let file = File::open(&temp.path)
            .map_err(|e| RemoteSessionError::Transport(format!("open sftp temp: {e}")))?;
        let bytes = read_bounded(file, (cap as u64).saturating_add(1))?;
        if bytes.len() > cap {
            return Err(RemoteSessionError::Transport(format!(
                "sftp file `{remote_path}` exceeds {cap} byte limit"
            )));
        }
        Ok(bytes)
    }
}

fn join_scoped<T>(
    handle: Option<std::thread::ScopedJoinHandle<'_, Result<T, RemoteSessionError>>>,
    label: &str,
    default: T,
) -> Result<T, RemoteSessionError> {
    handle.map_or(Ok(default), |h| {
        h.join().unwrap_or_else(|_| {
            Err(RemoteSessionError::Transport(format!(
                "{label} thread panicked"
            )))
        })
    })
}

fn request_from_argv(argv: Vec<String>, stdin: Vec<u8>) -> CommandRequest {
    let mut iter = argv.into_iter();
    CommandRequest {
        program: iter.next().unwrap_or_default(),
        args: iter.collect(),
        stdin,
    }
}

/// Build strict argv-only `ssh` invocation with hardened OpenSSH options.
pub fn build_ssh_argv(
    host: &ResolvedHost,
    opts: &SshInvocationOptions,
    remote_command: Option<&[String]>,
) -> Result<Vec<String>, RemoteSessionError> {
    let mut argv = vec!["ssh".to_owned()];
    append_common_options(&mut argv, host, opts, "-p")?;
    if opts.allocate_pty {
        argv.push("-tt".to_owned());
    }
    argv.push("--".to_owned());
    argv.push(format_target(host)?);

    if let Some(cmd) = remote_command
        && !cmd.is_empty()
    {
        if cmd.iter().any(|p| p.chars().any(char::is_control)) {
            return Err(RemoteSessionError::InvalidRequest(
                "remote command contains control character".to_owned(),
            ));
        }
        argv.push(
            cmd.iter()
                .map(|p| posix_single_quote(p))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    Ok(argv)
}

/// Build strict argv-only `sftp` invocation sharing the same hardened options.
pub fn build_sftp_argv(
    host: &ResolvedHost,
    opts: &SshInvocationOptions,
    batch_file: Option<&Path>,
) -> Result<Vec<String>, RemoteSessionError> {
    let mut argv = vec!["sftp".to_owned()];
    append_common_options(&mut argv, host, opts, "-P")?;
    if let Some(batch) = batch_file {
        let raw = batch.to_string_lossy();
        if raw != "-" {
            validate_local_path(batch).map_err(RemoteSessionError::InvalidRequest)?;
        }
        push_flag(&mut argv, "-b", raw.into_owned());
    }
    push_flag(&mut argv, "--", format_target(host)?);
    Ok(argv)
}

/// Build the argv-only command used to fetch `host`'s presented SSH host key.
pub fn build_host_key_fetch_request(
    host: &ResolvedHost,
    known_hosts_path: Option<&Path>,
) -> Result<CommandRequest, RemoteSessionError> {
    validate_host(&host.hostname).map_err(RemoteSessionError::InvalidRequest)?;
    let keyscan_args = [
        "-T".to_owned(),
        host.connect_timeout.max(1).to_string(),
        "-p".to_owned(),
        host.port.to_string(),
        "--".to_owned(),
        host.hostname.clone(),
    ];
    let jump_hops = host
        .proxy_jump
        .as_deref()
        .map(parse_proxy_jump_hops)
        .transpose()
        .map_err(RemoteSessionError::InvalidRequest)?
        .unwrap_or_default();
    let Some((last_hop, prior_hops)) = jump_hops.split_last() else {
        return Ok(CommandRequest {
            program: "ssh-keyscan".to_owned(),
            args: keyscan_args.into(),
            stdin: Vec::new(),
        });
    };
    let mut jump = SshConfig::default().resolve(&last_hop.host);
    jump.user = last_hop.user.clone();
    jump.port = last_hop.port.unwrap_or(DEFAULT_SSH_PORT);
    jump.proxy_jump = (!prior_hops.is_empty()).then(|| {
        prior_hops
            .iter()
            .map(super::ProxyJumpHop::format_canonical)
            .collect::<Vec<_>>()
            .join(",")
    });
    jump.server_alive_interval = host.server_alive_interval;
    jump.server_alive_count_max = host.server_alive_count_max;
    jump.connect_timeout = host.connect_timeout;
    let opts = SshInvocationOptions {
        known_hosts_path: known_hosts_path
            .map(Path::to_path_buf)
            .or_else(|| host.user_known_hosts_file.clone()),
        ..Default::default()
    };
    let mut remote_cmd = Vec::with_capacity(keyscan_args.len() + 1);
    remote_cmd.push("ssh-keyscan".to_owned());
    remote_cmd.extend(keyscan_args);
    Ok(request_from_argv(
        build_ssh_argv(&jump, &opts, Some(&remote_cmd))?,
        Vec::new(),
    ))
}

/// Explicit remote headless session selector (`--session <path>` or `-s <name_or_id>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteSessionTarget {
    Path(String),
    NameOrId(String),
}

impl RemoteSessionTarget {
    pub fn parse(raw: &str) -> Self {
        if raw.contains(['/', '\\']) || raw.starts_with(['.', '~']) || raw.ends_with(".jsonl") {
            Self::Path(raw.to_owned())
        } else {
            Self::NameOrId(raw.to_owned())
        }
    }
}

/// Paired remote headless launch argv and optional stdin LF-JSONL `resume` frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteHeadlessLaunch {
    pub argv: Vec<String>,
    pub resume_jsonl: Option<String>,
}

/// Build the canonical LF-JSONL `resume` frame (`{"type":"resume","from_sequence":N}\n`).
pub fn build_remote_resume_request(from_sequence: u64) -> Result<String, RemoteSessionError> {
    crate::synergy::bridge::build_resume_jsonl(from_sequence, None)
        .map_err(|err| RemoteSessionError::InvalidRequest(err.to_string()))
}

/// Build argv-only command launching a remote headless `zenpi` worker bridge.
pub fn build_remote_headless_argv(
    host: &ResolvedHost,
    opts: &SshInvocationOptions,
    session: &RemoteSessionTarget,
    remote_binary: &str,
) -> Result<Vec<String>, RemoteSessionError> {
    let invalid = RemoteSessionError::InvalidRequest;
    let (flag, operand) = match session {
        RemoteSessionTarget::Path(path) => {
            validate_remote_path(path)?;
            ("--session", path.as_str())
        }
        RemoteSessionTarget::NameOrId(id) => {
            let ok = ssh_word_safe(id)
                && id.len() <= 128
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
            if !ok {
                return Err(invalid(format!("unsafe session id `{id}`")));
            }
            ("-s", id.as_str())
        }
    };
    if !ssh_word_safe(remote_binary) {
        return Err(invalid(format!("unsafe remote binary `{remote_binary}`")));
    }
    let cmd = [remote_binary, "--mode", "headless", flag, operand].map(str::to_owned);
    build_ssh_argv(
        host,
        &SshInvocationOptions {
            allocate_pty: false,
            ..opts.clone()
        },
        Some(&cmd),
    )
}

/// Build a remote headless launch argv paired with the optional LF-JSONL
/// `{"type":"resume","from_sequence":N}\n` stdin frame.
pub fn build_remote_headless_launch(
    host: &ResolvedHost,
    opts: &SshInvocationOptions,
    session: &RemoteSessionTarget,
    from_sequence: Option<u64>,
    remote_binary: &str,
) -> Result<RemoteHeadlessLaunch, RemoteSessionError> {
    let argv = build_remote_headless_argv(host, opts, session, remote_binary)?;
    let resume_jsonl = from_sequence.map(build_remote_resume_request).transpose()?;
    Ok(RemoteHeadlessLaunch { argv, resume_jsonl })
}

/// LF-JSONL wire request routing `/btw <question>` over headless SSH transport
/// (`BtwExecutionTier::RemoteHeadlessJsonl`) with ZERO local `mmap` attempts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteBtwRequest {
    pub schema_version: u16,
    #[serde(rename = "type")]
    pub kind: String,
    pub tier: BtwExecutionTier,
    pub workspace_uri: String,
    pub request: BtwRequest,
}

impl RemoteBtwRequest {
    pub fn new(
        workspace_uri: impl Into<String>,
        request: BtwRequest,
    ) -> Result<Self, RemoteSessionError> {
        let uri = workspace_uri.into();
        let trimmed = uri.trim();
        if !trimmed.starts_with("ssh://") || RemoteWorkspaceSpec::parse(trimmed).is_err() {
            return Err(RemoteSessionError::InvalidRequest(format!(
                "remote /btw requires an `ssh://` workspace URI (got `{trimmed}`)"
            )));
        }
        request
            .validate()
            .map_err(|err| RemoteSessionError::InvalidRequest(err.to_string()))?;
        if let Some(profile) = &request.effective_profile {
            profile
                .validate()
                .map_err(|err| RemoteSessionError::InvalidRequest(err.to_string()))?;
        }
        Ok(Self {
            schema_version: crate::protocol::PROTOCOL_VERSION,
            kind: "btw".to_owned(),
            tier: BtwExecutionTier::RemoteHeadlessJsonl,
            workspace_uri: trimmed.to_owned(),
            request,
        })
    }

    pub fn to_lf_jsonl(&self) -> Result<String, RemoteSessionError> {
        if self.tier != BtwExecutionTier::RemoteHeadlessJsonl || self.kind != "btw" {
            return Err(RemoteSessionError::InvalidRequest(
                "invalid remote /btw tier".into(),
            ));
        }
        self.request
            .validate()
            .map_err(|e| RemoteSessionError::InvalidRequest(e.to_string()))?;
        encode_lf_jsonl(self)
    }

    pub fn from_lf_jsonl(line: &str) -> Result<Self, RemoteSessionError> {
        let parsed: Self = decode_lf_jsonl(line)?;
        if parsed.tier != BtwExecutionTier::RemoteHeadlessJsonl || parsed.kind != "btw" {
            return Err(RemoteSessionError::InvalidRequest(
                "invalid remote /btw frame".into(),
            ));
        }
        parsed
            .request
            .validate()
            .map_err(|e| RemoteSessionError::InvalidRequest(e.to_string()))?;
        Ok(parsed)
    }
}

/// LF-JSONL wire cancel frame propagating instant `Esc` cancellation for an
/// in-flight remote `ssh://` `/btw` side-question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteBtwCancel {
    pub schema_version: u16,
    #[serde(rename = "type")]
    pub kind: String,
    pub tier: BtwExecutionTier,
    pub request_id: String,
    pub parent_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl RemoteBtwCancel {
    pub fn new(
        request_id: impl Into<String>,
        parent_session_id: impl Into<String>,
        reason: Option<String>,
    ) -> Result<Self, RemoteSessionError> {
        let (request_id, parent_session_id) = (request_id.into(), parent_session_id.into());
        if [&request_id, &parent_session_id]
            .iter()
            .any(|id| id.trim().is_empty() || id.len() > 128 || id.chars().any(char::is_control))
            || reason
                .as_deref()
                .is_some_and(|r| r.len() > 512 || r.chars().any(char::is_control))
        {
            return Err(RemoteSessionError::InvalidRequest(
                "invalid remote /btw cancel".into(),
            ));
        }
        Ok(Self {
            schema_version: crate::protocol::PROTOCOL_VERSION,
            kind: "btw_cancel".to_owned(),
            tier: BtwExecutionTier::RemoteHeadlessJsonl,
            request_id,
            parent_session_id,
            reason,
        })
    }

    pub fn to_lf_jsonl(&self) -> Result<String, RemoteSessionError> {
        if self.tier != BtwExecutionTier::RemoteHeadlessJsonl || self.kind != "btw_cancel" {
            return Err(RemoteSessionError::InvalidRequest(
                "invalid remote /btw cancel".into(),
            ));
        }
        encode_lf_jsonl(self)
    }

    pub fn from_lf_jsonl(line: &str) -> Result<Self, RemoteSessionError> {
        let parsed: Self = decode_lf_jsonl(line)?;
        if parsed.tier != BtwExecutionTier::RemoteHeadlessJsonl || parsed.kind != "btw_cancel" {
            return Err(RemoteSessionError::InvalidRequest(
                "invalid remote /btw cancel".into(),
            ));
        }
        Ok(parsed)
    }
}

/// Complete remote SSH `/btw` dispatch plan (`ssh` argv + LF-JSONL stdin frame).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBtwDispatch {
    pub tier: BtwExecutionTier,
    pub argv: Vec<String>,
    pub request_jsonl: String,
    pub local_mmap_attempted: bool,
}

/// Build an argv-only remote SSH headless `/btw` dispatch plan strictly over
/// LF-JSONL with ZERO local filesystem / `mmap` slab access on `ssh://` paths.
pub fn build_remote_btw_dispatch(
    host: &ResolvedHost,
    opts: &SshInvocationOptions,
    session: &RemoteSessionTarget,
    workspace_uri: &str,
    request: BtwRequest,
    remote_binary: &str,
) -> Result<RemoteBtwDispatch, RemoteSessionError> {
    let wire = RemoteBtwRequest::new(workspace_uri, request)?;
    let request_jsonl = wire.to_lf_jsonl()?;
    let argv = build_remote_headless_argv(host, opts, session, remote_binary)?;
    Ok(RemoteBtwDispatch {
        tier: BtwExecutionTier::RemoteHeadlessJsonl,
        argv,
        request_jsonl,
        local_mmap_attempted: false,
    })
}

fn encode_lf_jsonl<T: Serialize>(value: &T) -> Result<String, RemoteSessionError> {
    let mut line = serde_json::to_string(value)
        .map_err(|err| RemoteSessionError::InvalidRequest(err.to_string()))?;
    if line.contains(['\n', '\r', '\0']) {
        return Err(RemoteSessionError::InvalidRequest(
            "LF-JSONL frame contains embedded control delimiter".to_owned(),
        ));
    }
    line.push('\n');
    Ok(line)
}

fn decode_lf_jsonl<T: for<'de> Deserialize<'de>>(raw: &str) -> Result<T, RemoteSessionError> {
    let body = raw.strip_suffix('\n').unwrap_or(raw);
    if body.is_empty() || body.contains(['\n', '\r', '\0']) {
        return Err(RemoteSessionError::InvalidRequest(
            "expected single-line LF-JSONL frame".to_owned(),
        ));
    }
    serde_json::from_str(body).map_err(|err| RemoteSessionError::InvalidRequest(err.to_string()))
}

/// Build argv-only command opening an interactive remote PTY shell session.
pub fn build_remote_pty_argv(
    host: &ResolvedHost,
    opts: &SshInvocationOptions,
    remote_cwd: Option<&str>,
) -> Result<Vec<String>, RemoteSessionError> {
    let mut pty_opts = opts.clone();
    pty_opts.allocate_pty = true;
    let mut argv = build_ssh_argv(host, &pty_opts, None)?;
    if let Some(cwd) = remote_cwd {
        validate_remote_path(cwd)?;
        argv.push(format!(
            "cd -- {} && exec \"${{SHELL:-/bin/sh}}\" -l",
            posix_single_quote(cwd)
        ));
    }
    Ok(argv)
}

#[derive(Debug, Clone)]
struct HostState {
    resolved: ResolvedHost,
    phase: ConnectionPhase,
    latency_ms: Option<u64>,
    active_sessions: u32,
    last_error: Option<String>,
}

#[derive(Debug, Clone)]
struct PendingChallenge {
    host_id: String,
    challenge: HostKeyChallenge,
    presented: PresentedHostKey,
    hop_index: usize,
    chain: Vec<ResolvedHost>,
}

/// Persistent keepalive/ControlMaster-aware SSH session manager fulfilling
/// [`RemoteSessionPort`] without ever importing terminal UI modules.
pub struct SshTransport {
    config: SshConfig,
    hosts: BTreeMap<String, HostState>,
    active_host_id: Option<String>,
    pending_challenge: Option<PendingChallenge>,
    session_accepted_once: BTreeMap<(String, u16, String, String), Vec<u8>>,
    known_hosts_path: PathBuf,
    runner: Box<dyn SshRunner>,
    recovery_snapshot: Option<SessionRecoverySnapshot>,
}

impl SshTransport {
    pub fn new(config: SshConfig, known_hosts_path: PathBuf, runner: Box<dyn SshRunner>) -> Self {
        let hosts = config
            .aliases()
            .into_iter()
            .map(|alias| {
                let resolved = config.resolve(&alias);
                (
                    alias,
                    HostState {
                        resolved,
                        phase: ConnectionPhase::Disconnected,
                        latency_ms: None,
                        active_sessions: 0,
                        last_error: None,
                    },
                )
            })
            .collect();
        Self {
            config,
            hosts,
            active_host_id: None,
            pending_challenge: None,
            session_accepted_once: BTreeMap::new(),
            known_hosts_path,
            runner,
            recovery_snapshot: None,
        }
    }

    fn options_for_chain(
        &self,
        resolved: &ResolvedHost,
        chain: &[ResolvedHost],
    ) -> Result<(SshInvocationOptions, Option<EphemeralFile>), RemoteSessionError> {
        let base_kh = self.effective_known_hosts(resolved);
        let ephemeral = self.materialize_ephemeral_known_hosts(&base_kh, chain)?;
        let kh = ephemeral.as_ref().map_or(base_kh, |g| g.path.clone());
        Ok((
            SshInvocationOptions {
                known_hosts_path: Some(kh),
                ..Default::default()
            },
            ephemeral,
        ))
    }

    fn prepare_sftp_argv(
        &self,
        host_id: &str,
    ) -> Result<(Vec<String>, Option<EphemeralFile>), RemoteSessionError> {
        let state = self.host_state(host_id)?;
        if state.phase != ConnectionPhase::Connected {
            return Err(RemoteSessionError::NotConnected(host_id.to_owned()));
        }
        let chain = self.resolve_chain(&state.resolved)?;
        let resolved = chain
            .last()
            .ok_or_else(|| RemoteSessionError::InvalidRequest("empty hop chain".to_owned()))?;
        let (opts, ephemeral) = self.options_for_chain(resolved, &chain)?;
        Ok((
            build_sftp_argv(resolved, &opts, Some(Path::new("-")))?,
            ephemeral,
        ))
    }

    /// List entries of a remote directory over SFTP (`batchMode`, `StrictHostKeyChecking=yes`).
    pub fn list_dir(
        &mut self,
        host_id: &str,
        remote_path: &str,
    ) -> Result<Vec<SftpEntry>, RemoteSessionError> {
        validate_remote_path(remote_path)?;
        let (argv, _ephemeral) = self.prepare_sftp_argv(host_id)?;
        let batch = format!("ls -la {}\n", sftp_quote(remote_path)?);
        let resp = self
            .runner
            .run(&request_from_argv(argv, batch.into_bytes()))?;
        if resp.exit_code != 0 {
            return Err(classify_ssh_error(&resp.stderr));
        }
        Ok(parse_sftp_listing(&resp.stdout))
    }

    /// Read a bounded file (capped at [`MAX_SFTP_READ_BYTES`]) over SFTP.
    pub fn read_file(
        &mut self,
        host_id: &str,
        remote_path: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, RemoteSessionError> {
        validate_remote_path(remote_path)?;
        if remote_path.ends_with('/') {
            return Err(RemoteSessionError::InvalidRequest(
                "remote file path must not end with `/`".to_owned(),
            ));
        }
        let cap = max_bytes.min(MAX_SFTP_READ_BYTES);
        let (argv, _ephemeral) = self.prepare_sftp_argv(host_id)?;
        self.runner.read_sftp_file(&argv, remote_path, cap)
    }

    fn connected_hop_options(
        &self,
        host_id: &str,
    ) -> Result<(ResolvedHost, SshInvocationOptions, Option<EphemeralFile>), RemoteSessionError>
    {
        let state = self.host_state(host_id)?;
        if state.phase != ConnectionPhase::Connected {
            return Err(RemoteSessionError::NotConnected(host_id.to_owned()));
        }
        let chain = self.resolve_chain(&state.resolved)?;
        let resolved = chain
            .last()
            .cloned()
            .ok_or_else(|| RemoteSessionError::InvalidRequest("empty hop chain".into()))?;
        let (opts, ephemeral) = self.options_for_chain(&resolved, &chain)?;
        Ok((resolved, opts, ephemeral))
    }

    /// Route `/btw <question>` on a remote `ssh://` workspace strictly over the
    /// headless LF-JSONL SSH transport (`BtwExecutionTier::RemoteHeadlessJsonl`),
    /// performing ZERO local `mmap` / filesystem slab attempts and propagating
    /// instant `Esc` cancellation via [`RemoteBtwCancel`].
    pub fn dispatch_remote_btw(
        &mut self,
        host_id: &str,
        session: &RemoteSessionTarget,
        workspace_uri: &str,
        request: BtwRequest,
        remote_binary: &str,
        cancelled: &AtomicBool,
    ) -> Result<BtwReceipt, RemoteSessionError> {
        let (request_id, parent_session_id) = (
            request.request_id.clone(),
            request.parent_session_id.clone(),
        );
        let started = Instant::now();
        let (resolved, opts, _ephemeral) = self.connected_hop_options(host_id)?;
        let dispatch = build_remote_btw_dispatch(
            &resolved,
            &opts,
            session,
            workspace_uri,
            request,
            remote_binary,
        )?;
        let abort = |transport: &mut Self, why: &str| -> Result<BtwReceipt, RemoteSessionError> {
            let cancel = RemoteBtwCancel::new(
                request_id.clone(),
                parent_session_id.clone(),
                Some(why.to_owned()),
            )?;
            let _ = transport.send_remote_btw_cancel_inner(
                &resolved,
                &opts,
                session,
                &cancel,
                remote_binary,
            );
            Ok(cancelled_remote_btw_receipt(
                request_id.clone(),
                started.elapsed().as_micros() as u64,
            ))
        };
        if cancelled.load(Ordering::Acquire) {
            return abort(self, "cancelled before remote dispatch");
        }
        let resp = self.runner.run(&request_from_argv(
            dispatch.argv,
            dispatch.request_jsonl.into_bytes(),
        ))?;
        if cancelled.load(Ordering::Acquire) {
            return abort(self, "cancelled by user");
        }
        if resp.exit_code != 0 {
            return Err(classify_ssh_error(&resp.stderr));
        }
        Ok(parse_remote_btw_response(
            &request_id,
            &resp.stdout,
            started.elapsed().as_micros() as u64,
        ))
    }

    /// Transmit an immediate LF-JSONL [`RemoteBtwCancel`] frame to abort an
    /// in-flight remote `ssh://` `/btw` side-question.
    pub fn cancel_remote_btw(
        &mut self,
        host_id: &str,
        session: &RemoteSessionTarget,
        cancel: &RemoteBtwCancel,
        remote_binary: &str,
    ) -> Result<String, RemoteSessionError> {
        let (resolved, opts, _ephemeral) = self.connected_hop_options(host_id)?;
        self.send_remote_btw_cancel_inner(&resolved, &opts, session, cancel, remote_binary)
    }

    fn send_remote_btw_cancel_inner(
        &mut self,
        resolved: &ResolvedHost,
        opts: &SshInvocationOptions,
        session: &RemoteSessionTarget,
        cancel: &RemoteBtwCancel,
        remote_binary: &str,
    ) -> Result<String, RemoteSessionError> {
        let wire = cancel.to_lf_jsonl()?;
        let argv = build_remote_headless_argv(resolved, opts, session, remote_binary)?;
        let resp = self
            .runner
            .run(&request_from_argv(argv, wire.as_bytes().to_vec()))?;
        if resp.exit_code != 0 {
            return Err(classify_ssh_error(&resp.stderr));
        }
        Ok(wire)
    }

    fn fail_host(&mut self, host_id: &str, err: RemoteSessionError) -> RemoteSessionError {
        if let Some(state) = self.hosts.get_mut(host_id) {
            state.phase = ConnectionPhase::Failed;
            state.last_error = Some(err.to_string());
        }
        err
    }

    fn host_state(&self, host_id: &str) -> Result<&HostState, RemoteSessionError> {
        self.hosts
            .get(host_id)
            .ok_or_else(|| RemoteSessionError::InvalidRequest(format!("unknown host `{host_id}`")))
    }

    fn effective_known_hosts(&self, resolved: &ResolvedHost) -> PathBuf {
        resolved
            .user_known_hosts_file
            .clone()
            .unwrap_or_else(|| self.known_hosts_path.clone())
    }

    fn resolve_chain(
        &self,
        resolved: &ResolvedHost,
    ) -> Result<Vec<ResolvedHost>, RemoteSessionError> {
        self.config
            .resolve_jump_chain(resolved)
            .map_err(RemoteSessionError::InvalidRequest)
    }

    fn materialize_ephemeral_known_hosts(
        &self,
        base_known_hosts: &Path,
        chain: &[ResolvedHost],
    ) -> Result<Option<EphemeralFile>, RemoteSessionError> {
        let extra_lines: Vec<String> = chain
            .iter()
            .flat_map(|hop| {
                let lower = hop.hostname.to_ascii_lowercase();
                self.session_accepted_once
                    .iter()
                    .filter(move |((host, port, _, _), _)| *host == lower && *port == hop.port)
                    .map(|((host, port, key_type, _), blob)| {
                        format!(
                            "{} {} {}\n",
                            super::known_hosts::format_host_token(host, *port),
                            key_type,
                            STANDARD.encode(blob)
                        )
                    })
            })
            .collect();
        if extra_lines.is_empty() {
            return Ok(None);
        }
        let mut content = read_bounded_known_hosts(base_known_hosts)
            .map_err(|err| match err {
                KnownHostsError::SymlinkRefused(_) | KnownHostsError::InvalidInput(_) => {
                    RemoteSessionError::HostKeyRejected(err.to_string())
                }
                other => RemoteSessionError::Transport(other.to_string()),
            })?
            .unwrap_or_default();
        if !content.is_empty() && !content.ends_with(b"\n") {
            content.push(b'\n');
        }
        for line in extra_lines {
            content.extend_from_slice(line.as_bytes());
        }
        let mut guard = EphemeralFile::create("zenpi-accept-once")?;
        guard.write_all_and_flush(&content)?;
        Ok(Some(guard))
    }

    fn verify_chain_from(
        &mut self,
        host_id: &str,
        chain: Vec<ResolvedHost>,
        start_index: usize,
    ) -> Result<ConnectionPhase, RemoteSessionError> {
        for idx in start_index..chain.len() {
            let hop = &chain[idx];
            let kh_path = self.effective_known_hosts(hop);
            let jump_base_kh =
                self.effective_known_hosts(if idx > 0 { &chain[idx - 1] } else { hop });
            let _ephemeral =
                self.materialize_ephemeral_known_hosts(&jump_base_kh, &chain[..idx])?;
            let fetch_kh = _ephemeral
                .as_ref()
                .map_or(jump_base_kh.as_path(), |g| g.path.as_path());
            let presented = self
                .runner
                .fetch_host_key_with_known_hosts(hop, Some(fetch_kh))
                .map_err(|err| self.fail_host(host_id, err))?;
            let verification = verify_host_key(
                &kh_path,
                &hop.hostname,
                hop.port,
                &presented.key_type,
                &presented.key_blob,
            )
            .map_err(|err| {
                self.fail_host(
                    host_id,
                    RemoteSessionError::HostKeyRejected(err.to_string()),
                )
            })?;
            match verification {
                HostKeyVerification::Verified { .. } => {}
                HostKeyVerification::Unknown(c)
                    if self.session_accepted_once.contains_key(&challenge_key(&c)) => {}
                HostKeyVerification::Unknown(challenge) => {
                    self.park_challenge(host_id, challenge, presented, idx, chain, None);
                    return Ok(ConnectionPhase::HostKeyPrompt);
                }
                HostKeyVerification::Mismatch(challenge)
                | HostKeyVerification::Revoked(challenge) => {
                    let msg = format!(
                        "MITM alert: host key mismatch or revocation for `{}`",
                        challenge.host
                    );
                    self.park_challenge(
                        host_id,
                        challenge,
                        presented,
                        idx,
                        chain,
                        Some(msg.clone()),
                    );
                    return Err(RemoteSessionError::HostKeyRejected(msg));
                }
            }
        }
        self.pending_challenge = None;
        self.complete_handshake(host_id, &chain)
    }

    fn park_challenge(
        &mut self,
        host_id: &str,
        challenge: HostKeyChallenge,
        presented: PresentedHostKey,
        hop_index: usize,
        chain: Vec<ResolvedHost>,
        error_msg: Option<String>,
    ) {
        if let Some(state) = self.hosts.get_mut(host_id) {
            state.phase = ConnectionPhase::HostKeyPrompt;
            if let Some(msg) = error_msg {
                state.last_error = Some(msg);
            }
        }
        self.pending_challenge = Some(PendingChallenge {
            host_id: host_id.to_owned(),
            challenge,
            presented,
            hop_index,
            chain,
        });
    }

    fn complete_handshake(
        &mut self,
        host_id: &str,
        chain: &[ResolvedHost],
    ) -> Result<ConnectionPhase, RemoteSessionError> {
        let resolved = chain
            .last()
            .ok_or_else(|| RemoteSessionError::InvalidRequest("empty hop chain".to_owned()))?;
        let (opts, _ephemeral_guard) = self.options_for_chain(resolved, chain)?;
        let argv = build_ssh_argv(resolved, &opts, Some(&["true".to_owned()]))?;
        let started = Instant::now();
        let resp = self
            .runner
            .run(&request_from_argv(argv, Vec::new()))
            .map_err(|err| self.fail_host(host_id, err))?;
        if resp.exit_code != 0 {
            return Err(self.fail_host(host_id, classify_ssh_error(&resp.stderr)));
        }
        let latency_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        if let Some(state) = self.hosts.get_mut(host_id) {
            state.phase = ConnectionPhase::Connected;
            state.latency_ms = Some(latency_ms);
            state.active_sessions = state.active_sessions.max(1);
            state.last_error = None;
        }
        Ok(ConnectionPhase::Connected)
    }
}

impl RemoteSessionPort for SshTransport {
    fn phase(&self) -> ConnectionPhase {
        self.active_host_id
            .as_ref()
            .and_then(|id| self.hosts.get(id))
            .map_or(ConnectionPhase::Disconnected, |h| h.phase)
    }

    fn hosts(&self) -> Vec<RemoteHostSummary> {
        self.hosts
            .iter()
            .map(|(id, h)| RemoteHostSummary {
                id: id.clone(),
                alias: h.resolved.alias.clone(),
                host: h.resolved.hostname.clone(),
                port: h.resolved.port,
                user: h.resolved.user.clone().unwrap_or_default(),
                phase: h.phase,
                latency_ms: h.latency_ms,
                active_sessions: h.active_sessions,
                last_error: h.last_error.clone(),
            })
            .collect()
    }

    fn pending_host_key(&self) -> Option<HostKeyChallenge> {
        self.pending_challenge.as_ref().map(|p| p.challenge.clone())
    }

    fn resolve_host_key(
        &mut self,
        challenge: &HostKeyChallenge,
        decision: HostKeyDecision,
    ) -> Result<(), RemoteSessionError> {
        let pending = self.pending_challenge.take().ok_or_else(|| {
            RemoteSessionError::InvalidRequest("no pending host key challenge".to_owned())
        })?;
        if &pending.challenge != challenge {
            self.pending_challenge = Some(pending);
            return Err(RemoteSessionError::InvalidRequest(
                "host key challenge does not match pending prompt".to_owned(),
            ));
        }
        let PendingChallenge {
            host_id,
            presented,
            hop_index,
            chain,
            ..
        } = pending;
        if decision == HostKeyDecision::Reject {
            return Err(self.fail_host(
                &host_id,
                RemoteSessionError::HostKeyRejected(challenge.host.clone()),
            ));
        }
        if challenge.is_mismatch {
            return Err(self.fail_host(
                &host_id,
                RemoteSessionError::HostKeyRejected(format!(
                    "mismatched or revoked host key for `{}`",
                    challenge.host
                )),
            ));
        }
        if decision == HostKeyDecision::AcceptOnce {
            self.session_accepted_once
                .insert(challenge_key(challenge), presented.key_blob);
        } else {
            let hop = chain.get(hop_index).ok_or_else(|| {
                RemoteSessionError::InvalidRequest("invalid hop index".to_owned())
            })?;
            let kh = self.effective_known_hosts(hop);
            record_tofu_entry(
                &kh,
                &challenge.host,
                challenge.port,
                &presented.key_type,
                &presented.key_blob,
            )
            .map_err(|err| RemoteSessionError::HostKeyRejected(err.to_string()))?;
        }
        if let Some(state) = self.hosts.get_mut(&host_id) {
            state.phase = ConnectionPhase::Handshaking;
            state.last_error = None;
        }
        self.verify_chain_from(&host_id, chain, hop_index + 1)
            .map(|_| ())
    }

    fn connect(&mut self, host_id: &str) -> Result<ConnectionPhase, RemoteSessionError> {
        let resolved = self.host_state(host_id)?.resolved.clone();
        self.active_host_id = Some(host_id.to_owned());
        if let Some(state) = self.hosts.get_mut(host_id) {
            state.phase = ConnectionPhase::Connecting;
            state.last_error = None;
        }
        let chain = self
            .resolve_chain(&resolved)
            .map_err(|err| self.fail_host(host_id, err))?;
        if let Some(state) = self.hosts.get_mut(host_id) {
            state.phase = ConnectionPhase::Handshaking;
        }
        self.verify_chain_from(host_id, chain, 0)
    }

    fn disconnect(&mut self, host_id: &str) -> Result<(), RemoteSessionError> {
        let resolved = self.host_state(host_id)?.resolved.clone();
        if self
            .pending_challenge
            .as_ref()
            .is_some_and(|p| p.host_id == host_id)
        {
            self.pending_challenge = None;
        }
        let chain = self
            .resolve_chain(&resolved)
            .unwrap_or_else(|_| vec![resolved]);
        self.session_accepted_once.retain(|(h, p, _, _), _| {
            !chain
                .iter()
                .any(|hop| hop.hostname.eq_ignore_ascii_case(h) && hop.port == *p)
        });
        if let Some(state) = self.hosts.get_mut(host_id) {
            state.phase = ConnectionPhase::Disconnected;
            state.active_sessions = 0;
            state.latency_ms = None;
        }
        Ok(())
    }

    fn retry_now(&mut self, host_id: &str) -> Result<ConnectionPhase, RemoteSessionError> {
        let state = self.host_state(host_id)?;
        let mitm_pending = self
            .pending_challenge
            .as_ref()
            .is_some_and(|p| p.host_id == host_id && p.challenge.is_mismatch)
            || (state.phase == ConnectionPhase::HostKeyPrompt
                && state
                    .last_error
                    .as_deref()
                    .is_some_and(|e| e.contains("MITM alert")));
        if mitm_pending {
            return Err(RemoteSessionError::HostKeyRejected(format!(
                "MITM alert: refusing retry while host key mismatch is pending for `{}`",
                state.resolved.hostname
            )));
        }
        self.connect(host_id)
    }

    fn capture_recovery(&self) -> Option<SessionRecoverySnapshot> {
        self.recovery_snapshot.clone()
    }

    fn resume_from_snapshot(
        &mut self,
        snapshot: &SessionRecoverySnapshot,
    ) -> Result<(), RemoteSessionError> {
        snapshot
            .validate()
            .map_err(|err| RemoteSessionError::InvalidRequest(err.to_string()))?;
        super::recovery::validate_recovery_snapshot_secret_free(snapshot)
            .map_err(|err| RemoteSessionError::InvalidRequest(err.to_string()))?;
        let mut reconciled = snapshot.clone();
        if let Some(prev) = &self.recovery_snapshot
            && prev.workspace_id == snapshot.workspace_id
            && prev.page_id == snapshot.page_id
            && let Some(prev_profile) = &prev.effective_profile
        {
            let kept = super::recovery::reconcile_recovered_profile(
                prev_profile,
                snapshot.effective_profile.as_ref(),
                false,
            )
            .map_err(|err| RemoteSessionError::InvalidRequest(err.to_string()))?;
            reconciled.effective_profile = Some(kept);
        }
        if let Some(host_id) = &reconciled.host_id
            && self.hosts.contains_key(host_id)
        {
            self.active_host_id = Some(host_id.clone());
        }
        self.recovery_snapshot = Some(reconciled);
        Ok(())
    }
}

fn cancelled_remote_btw_receipt(request_id: String, spawn_to_wire_us: u64) -> BtwReceipt {
    BtwReceipt {
        schema_version: BTW_CONTRACT_SCHEMA_VERSION,
        request_id,
        status: BtwStatus::Cancelled,
        answer: String::new(),
        metrics: BtwMetrics {
            tier: BtwExecutionTier::RemoteHeadlessJsonl,
            spawn_to_wire_us,
            cancelled: true,
            ..BtwMetrics::default()
        },
        error: None,
    }
}

fn parse_remote_btw_response(request_id: &str, stdout: &[u8], spawn_to_wire_us: u64) -> BtwReceipt {
    let mut streamed = String::new();
    let mut final_answer: Option<String> = None;
    let mut status = BtwStatus::Completed;
    let mut error: Option<String> = None;
    for raw in String::from_utf8_lossy(stdout).lines().map(str::trim) {
        if raw.is_empty() {
            continue;
        }
        if let Ok(mut receipt) = serde_json::from_str::<BtwReceipt>(raw) {
            receipt.metrics.tier = BtwExecutionTier::RemoteHeadlessJsonl;
            receipt.metrics.spawn_to_wire_us = spawn_to_wire_us;
            return receipt;
        }
        if let Ok(event) = serde_json::from_str::<BtwEvent>(raw) {
            match event {
                BtwEvent::TextDelta { delta, .. } => streamed.push_str(&delta),
                BtwEvent::Completed { answer, .. } => {
                    final_answer = Some(answer);
                    status = BtwStatus::Completed;
                }
                BtwEvent::Cancelled { .. } => status = BtwStatus::Cancelled,
                BtwEvent::Failed { error: err, .. } => {
                    status = BtwStatus::Failed;
                    error = Some(err);
                }
                BtwEvent::Started { .. } | BtwEvent::ReasoningDelta { .. } => {}
            }
        }
    }
    let cancelled = matches!(status, BtwStatus::Cancelled);
    BtwReceipt {
        schema_version: BTW_CONTRACT_SCHEMA_VERSION,
        request_id: request_id.to_owned(),
        status,
        answer: if cancelled {
            String::new()
        } else {
            final_answer.unwrap_or(streamed)
        },
        metrics: BtwMetrics {
            tier: BtwExecutionTier::RemoteHeadlessJsonl,
            spawn_to_wire_us,
            cancelled,
            ..BtwMetrics::default()
        },
        error,
    }
}

fn challenge_key(c: &HostKeyChallenge) -> (String, u16, String, String) {
    (
        c.host.to_ascii_lowercase(),
        c.port,
        c.key_type.clone(),
        c.fingerprint_sha256.clone(),
    )
}

fn push_flag(argv: &mut Vec<String>, flag: &str, value: String) {
    argv.push(flag.to_owned());
    argv.push(value);
}

fn append_common_options(
    argv: &mut Vec<String>,
    host: &ResolvedHost,
    opts: &SshInvocationOptions,
    port_flag: &str,
) -> Result<(), RemoteSessionError> {
    let invalid = RemoteSessionError::InvalidRequest;
    for opt in [
        "StrictHostKeyChecking=yes".to_owned(),
        format!("BatchMode={}", if opts.batch_mode { "yes" } else { "no" }),
        "ForwardAgent=no".to_owned(),
        format!("ServerAliveInterval={}", host.server_alive_interval),
        format!("ServerAliveCountMax={}", host.server_alive_count_max),
        format!("ConnectTimeout={}", host.connect_timeout),
        "ControlMaster=auto".to_owned(),
        "ControlPersist=60".to_owned(),
    ] {
        push_flag(argv, "-o", opt);
    }
    if let Some(ctrl) = &opts.control_path {
        validate_local_path(ctrl).map_err(invalid)?;
        push_flag(argv, "-o", format!("ControlPath={}", ctrl.display()));
    }
    if let Some(kh) = opts
        .known_hosts_path
        .as_ref()
        .or(host.user_known_hosts_file.as_ref())
    {
        validate_local_path(kh).map_err(invalid)?;
        push_flag(argv, "-o", format!("UserKnownHostsFile={}", kh.display()));
    }
    for identity in &host.identity_files {
        validate_local_path(identity).map_err(invalid)?;
        push_flag(argv, "-i", identity.display().to_string());
    }
    if host.port != DEFAULT_SSH_PORT {
        push_flag(argv, port_flag, host.port.to_string());
    }
    if let Some(jump) = &host.proxy_jump {
        validate_proxy_jump(jump).map_err(invalid)?;
        if !jump.eq_ignore_ascii_case("none") {
            push_flag(argv, "-J", jump.clone());
        }
    }
    Ok(())
}

fn format_target(host: &ResolvedHost) -> Result<String, RemoteSessionError> {
    validate_host(&host.hostname).map_err(RemoteSessionError::InvalidRequest)?;
    match &host.user {
        Some(user) => {
            validate_user(user).map_err(RemoteSessionError::InvalidRequest)?;
            Ok(format!("{user}@{}", host.hostname))
        }
        None => Ok(host.hostname.clone()),
    }
}

fn validate_remote_path(path: &str) -> Result<(), RemoteSessionError> {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.starts_with('-')
        || path.chars().any(char::is_control)
    {
        return Err(RemoteSessionError::InvalidRequest(
            "unsafe remote path".to_owned(),
        ));
    }
    Ok(())
}

fn posix_single_quote(value: &str) -> String {
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':' | '@'))
    {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn sftp_quote(value: &str) -> Result<String, RemoteSessionError> {
    if value.chars().any(char::is_control) {
        return Err(RemoteSessionError::InvalidRequest(
            "sftp path contains control character".to_owned(),
        ));
    }
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

fn parse_keyscan_output(bytes: &[u8]) -> Result<PresentedHostKey, RemoteSessionError> {
    let mut fallback: Option<PresentedHostKey> = None;
    for line in String::from_utf8_lossy(bytes).lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (_, Some(key_type), Some(key_b64)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Ok(key_blob) = STANDARD.decode(key_b64) else {
            continue;
        };
        if key_blob.is_empty() {
            continue;
        }
        let candidate = PresentedHostKey {
            key_type: key_type.to_owned(),
            key_blob,
        };
        if candidate.key_type == "ssh-ed25519" {
            return Ok(candidate);
        }
        fallback.get_or_insert(candidate);
    }
    fallback.ok_or_else(|| {
        RemoteSessionError::Transport("no usable host key returned by ssh-keyscan".to_owned())
    })
}

fn parse_sftp_listing(bytes: &[u8]) -> Vec<SftpEntry> {
    let mut entries = Vec::new();
    for line in String::from_utf8_lossy(bytes).lines().map(str::trim) {
        if entries.len() >= MAX_SFTP_ENTRIES {
            break;
        }
        if line.is_empty()
            || ["sftp>", "total ", "Connected to "]
                .iter()
                .any(|p| line.starts_with(p))
        {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let entry = if fields.len() >= 9 {
            let name = fields[8..].join(" ");
            (name != "." && name != "..").then(|| SftpEntry {
                name,
                is_dir: fields[0].starts_with('d'),
                size: fields[4].parse().ok(),
            })
        } else {
            (line != "." && line != "..").then(|| SftpEntry {
                name: line.trim_end_matches('/').to_owned(),
                is_dir: line.ends_with('/'),
                size: None,
            })
        };
        if let Some(e) = entry {
            entries.push(e);
        }
    }
    entries
}

fn classify_ssh_error(raw_stderr: &[u8]) -> RemoteSessionError {
    let clean = redact_text(&String::from_utf8_lossy(raw_stderr), &[]);
    let stderr = clean.trim();
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("permission denied") || lower.contains("authentication failed") {
        RemoteSessionError::AuthFailed(stderr.to_owned())
    } else if lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
    {
        RemoteSessionError::HostKeyRejected(stderr.to_owned())
    } else if lower.contains("timed out") || lower.contains("operation timed out") {
        RemoteSessionError::Timeout(stderr.to_owned())
    } else {
        RemoteSessionError::Transport(stderr.to_owned())
    }
}

fn read_bounded(mut reader: impl Read, limit: u64) -> Result<Vec<u8>, RemoteSessionError> {
    let mut buf = Vec::new();
    reader
        .by_ref()
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(|err| RemoteSessionError::Transport(format!("read failed: {err}")))?;
    Ok(buf)
}

struct EphemeralFile {
    dir: PathBuf,
    path: PathBuf,
    file: Option<File>,
}

impl EphemeralFile {
    fn create(prefix: &str) -> Result<Self, RemoteSessionError> {
        let (base, pid) = (std::env::temp_dir(), std::process::id());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let create_err =
            |err| RemoteSessionError::Transport(format!("ephemeral file creation failed: {err}"));
        for _ in 0..32 {
            let seq = EPHEMERAL_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("zenpi-ssh-{pid}-{nanos}-{seq}"));
            let mut builder = fs::DirBuilder::new();
            builder.recursive(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(create_err(e)),
            }
            if let Err(err) = crate::synergy::durable::ensure_private_dir(&dir) {
                let _ = fs::remove_dir(&dir);
                return Err(RemoteSessionError::Transport(format!(
                    "private ephemeral dir failed: {err}"
                )));
            }
            let path = dir.join(prefix);
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        dir,
                        path,
                        file: Some(file),
                    });
                }
                Err(e) => {
                    let _ = fs::remove_dir(&dir);
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(create_err(e));
                    }
                }
            }
        }
        Err(RemoteSessionError::Transport(
            "failed to allocate ephemeral file".to_owned(),
        ))
    }

    fn write_all_and_flush(&mut self, bytes: &[u8]) -> Result<(), RemoteSessionError> {
        let mut file = self.file.take().ok_or_else(|| {
            RemoteSessionError::Transport("ephemeral file handle already closed".to_owned())
        })?;
        file.write_all(bytes)
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all())
            .map_err(|err| {
                RemoteSessionError::Transport(format!("write ephemeral known_hosts: {err}"))
            })
    }
}

impl Drop for EphemeralFile {
    fn drop(&mut self) {
        self.file.take();
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::{EphemeralFile, validate_local_path};
    use std::fs;
    use std::path::Path;

    #[test]
    fn ephemeral_file_uses_private_dir_and_validate_local_path_rejects_whitespace() {
        for bad in ["/tmp/has space", "/tmp/has\ttab", "/tmp/has\u{00a0}nbsp"] {
            assert!(validate_local_path(Path::new(bad)).is_err());
        }
        assert!(validate_local_path(Path::new("/tmp/safe_path")).is_ok());

        let (dir, path) = {
            let mut guard = EphemeralFile::create("zenpi-test").unwrap();
            guard.write_all_and_flush(b"secret").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode(&guard.dir), 0o700);
                assert_eq!(mode(&guard.path), 0o600);
            }
            assert_eq!(fs::read(&guard.path).unwrap(), b"secret");
            (guard.dir.clone(), guard.path.clone())
        };
        assert!(!path.exists() && !dir.exists());
    }
}
