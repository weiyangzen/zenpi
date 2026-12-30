//! Relocated SSH transport, `known_hosts`, `~/.ssh/config`, and remote fleet
//! unit tests (`ZPO-005`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::hmac;
use tempfile::TempDir;

use zenpi::ssh::fleet::{
    FleetError, HostSource, MAX_INVENTORY_BYTES, RemoteFleet, RemoteWorkerNode,
    load_zenterm_profiles, parse_zenterm_profiles_bytes,
};
use zenpi::ssh::known_hosts::{
    HostKeyVerification, KnownHostMarker, MAX_KNOWN_HOSTS_BYTES, parse_known_hosts,
    record_tofu_entry, sha256_fingerprint, verify_host_key,
};
use zenpi::ssh::reconnect::{ReconnectAttemptOutcome, ReconnectDialer, ZeroJitter};
use zenpi::ssh::transport::{
    CommandRequest, CommandResponse, PresentedHostKey, RemoteSessionTarget, SshInvocationOptions,
    SshRunner, SshTransport, SystemSshRunner, build_remote_headless_argv,
    build_remote_headless_launch, build_remote_pty_argv, build_sftp_argv, build_ssh_argv,
};
use zenpi::ssh::{
    MAX_SFTP_READ_BYTES, ResolvedHost, SshConfigError, load_ssh_config, parse_ssh_config,
    resolve_host, ssh_word_safe,
};
use zenpi::synergy::agent_graph::{
    AgentEdgeKind, AgentRuntimeMode, AgentStatus, parse_agent_graph_bytes, partition_agent_graph,
    to_json_bytes,
};
use zenpi::synergy::bento::BentoLayoutSpec;
use zenpi::synergy::{
    ConnectionPhase, HostKeyChallenge, HostKeyDecision, RemoteHostSummary, RemoteSessionError,
    RemoteSessionPort, SYNERGY_SCHEMA_VERSION, SessionRecoverySnapshot,
};

#[derive(Clone, Default)]
struct MockState {
    calls: Vec<CommandRequest>,
    sftp_reads: Vec<(Vec<String>, String, usize)>,
    presented_key: Option<PresentedHostKey>,
    run_response: Option<CommandResponse>,
    file_bytes: Vec<u8>,
    fail_run: Option<RemoteSessionError>,
}

struct MockRunner {
    state: Arc<Mutex<MockState>>,
}

impl SshRunner for MockRunner {
    fn run(&mut self, request: &CommandRequest) -> Result<CommandResponse, RemoteSessionError> {
        let mut st = self.state.lock().unwrap();
        st.calls.push(request.clone());
        if let Some(err) = st.fail_run.clone() {
            return Err(err);
        }
        Ok(st.run_response.clone().unwrap_or(CommandResponse {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }))
    }

    fn fetch_host_key(
        &mut self,
        _host: &ResolvedHost,
    ) -> Result<PresentedHostKey, RemoteSessionError> {
        let st = self.state.lock().unwrap();
        st.presented_key
            .clone()
            .ok_or_else(|| RemoteSessionError::Transport("missing mock key".to_owned()))
    }

    fn read_sftp_file(
        &mut self,
        sftp_argv: &[String],
        remote_path: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, RemoteSessionError> {
        let mut st = self.state.lock().unwrap();
        st.sftp_reads
            .push((sftp_argv.to_vec(), remote_path.to_owned(), max_bytes));
        if st.file_bytes.len() > max_bytes {
            return Err(RemoteSessionError::Transport("exceeds limit".to_owned()));
        }
        Ok(st.file_bytes.clone())
    }
}

fn sample_key(seed: u8) -> PresentedHostKey {
    PresentedHostKey {
        key_type: "ssh-ed25519".to_owned(),
        key_blob: vec![seed; 32],
    }
}

fn sample_challenge(host: &str) -> HostKeyChallenge {
    HostKeyChallenge {
        host: host.to_owned(),
        port: 22,
        key_type: "ssh-ed25519".to_owned(),
        fingerprint_sha256: "SHA256:newbadkey".to_owned(),
        previous_fingerprint: Some("SHA256:goodkey".to_owned()),
        is_mismatch: true,
    }
}

struct StubDialer {
    key: PresentedHostKey,
    establish_ok: bool,
}

impl ReconnectDialer for StubDialer {
    fn fetch_host_key(&mut self, _host_id: &str) -> Result<PresentedHostKey, String> {
        Ok(self.key.clone())
    }

    fn establish(&mut self, _host_id: &str) -> Result<(), String> {
        if self.establish_ok {
            Ok(())
        } else {
            Err("connection refused".to_owned())
        }
    }
}

fn assert_hardened_argv(argv: &[String]) {
    assert!(
        argv.windows(2)
            .any(|w| w == ["-o", "StrictHostKeyChecking=yes"])
    );
    assert!(argv.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
    assert!(argv.windows(2).any(|w| w == ["-o", "ForwardAgent=no"]));
    assert!(
        argv.windows(2)
            .any(|w| w == ["-o", "ServerAliveInterval=10"])
    );
    assert!(
        argv.windows(2)
            .any(|w| w == ["-o", "ServerAliveCountMax=3"])
    );
    assert!(argv.windows(2).any(|w| w == ["-o", "ConnectTimeout=10"]));
    assert!(argv.windows(2).any(|w| w == ["-o", "ControlMaster=auto"]));
    assert!(argv.windows(2).any(|w| w == ["-o", "ControlPersist=60"]));
    assert!(argv.iter().any(|a| a == "--"));
    assert!(!argv.iter().any(|a| {
        let lower = a.to_ascii_lowercase();
        lower.starts_with("stricthostkeychecking=") && !lower.ends_with("=yes")
    }));
}

#[test]
fn ssh_word_safe_rejects_option_injection_and_control_chars() {
    assert!(ssh_word_safe("prod.example.com"));
    assert!(ssh_word_safe("user_1"));
    assert!(!ssh_word_safe(""));
    assert!(!ssh_word_safe("-oProxyCommand=id"));
    assert!(!ssh_word_safe("host name"));
    assert!(!ssh_word_safe("host\nname"));
    assert!(!ssh_word_safe("host\0name"));
}

#[test]
fn ssh_config_parses_wildcards_negation_match_boundary_and_include() {
    let dir = TempDir::new().unwrap();
    let conf_d = dir.path().join("conf.d");
    fs::create_dir_all(&conf_d).unwrap();
    fs::write(
        conf_d.join("10-prod.conf"),
        r#"
        Host prod-* !prod-canary
          HostName 10.0.1.10
          User deploy
          Port 2222
          IdentityFile ~/.ssh/prod_key
          ProxyJump bastion.example.com:2200
          ForwardAgent yes
        "#,
    )
    .unwrap();
    let main = dir.path().join("config");
    fs::write(
        &main,
        r#"
        Include conf.d/*.conf
        Host *
          User fallback
          IdentityFile ~/.ssh/default_key
        Match host *.internal
          User should_not_leak
        "#,
    )
    .unwrap();

    let cfg = load_ssh_config(&main).unwrap();
    let prod = resolve_host(&cfg, "prod-api");
    assert_eq!(prod.hostname, "10.0.1.10");
    assert_eq!(prod.user.as_deref(), Some("deploy"));
    assert_eq!(prod.port, 2222);
    assert_eq!(prod.proxy_jump.as_deref(), Some("bastion.example.com:2200"));
    assert!(!prod.forward_agent, "ForwardAgent must default to false");
    assert_eq!(prod.identity_files.len(), 2);

    let canary = resolve_host(&cfg, "prod-canary");
    assert_eq!(canary.hostname, "prod-canary");
    assert_eq!(canary.user.as_deref(), Some("fallback"));
}

#[test]
fn ssh_config_enforces_include_depth_and_cycle_detection() {
    let dir = TempDir::new().unwrap();
    let a = dir.path().join("a.conf");
    let b = dir.path().join("b.conf");
    fs::write(&a, format!("Include {}\n", b.display())).unwrap();
    fs::write(&b, format!("Include {}\n", a.display())).unwrap();
    assert!(matches!(
        load_ssh_config(&a),
        Err(SshConfigError::IncludeCycle(_))
    ));

    let mut prev = dir.path().join("d0.conf");
    fs::write(&prev, "Host leaf\n  HostName leaf.local\n").unwrap();
    for i in 1..=10 {
        let next = dir.path().join(format!("d{i}.conf"));
        fs::write(&next, format!("Include {}\n", prev.display())).unwrap();
        prev = next;
    }
    assert!(matches!(
        load_ssh_config(&prev),
        Err(SshConfigError::IncludeDepthExceeded)
    ));
}

#[test]
fn known_hosts_verifies_plain_port_comma_revoked_and_hashed_entries() {
    let dir = TempDir::new().unwrap();
    let kh = dir.path().join("known_hosts");
    let key_ok = sample_key(7);
    let key_bad = sample_key(9);
    let key_revoked = sample_key(11);
    let salt = b"01234567890123456789";
    let hashed_host = "[hashed.example]:2222";
    let tag = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, salt),
        hashed_host.as_bytes(),
    );
    let hashed_entry = format!(
        "|1|{}|{}",
        STANDARD.encode(salt),
        STANDARD.encode(tag.as_ref())
    );

    let content = format!(
        "web.example,10.0.0.5 ssh-ed25519 {}\n\
         @revoked rev.example ssh-ed25519 {}\n\
         {} ssh-ed25519 {}\n",
        STANDARD.encode(&key_ok.key_blob),
        STANDARD.encode(&key_revoked.key_blob),
        hashed_entry,
        STANDARD.encode(&key_ok.key_blob),
    );
    fs::write(&kh, &content).unwrap();
    let parsed = parse_known_hosts(&content).unwrap();
    assert!(parsed.has_hashed_entries);
    assert_eq!(parsed.entries[1].marker, KnownHostMarker::Revoked);
    assert!(parsed.entries[2].is_hashed());

    assert!(matches!(
        verify_host_key(&kh, "web.example", 22, "ssh-ed25519", &key_ok.key_blob).unwrap(),
        HostKeyVerification::Verified { .. }
    ));
    assert!(matches!(
        verify_host_key(&kh, "10.0.0.5", 22, "ssh-ed25519", &key_ok.key_blob).unwrap(),
        HostKeyVerification::Verified { .. }
    ));
    let unknown =
        verify_host_key(&kh, "web.example", 2222, "ssh-ed25519", &key_ok.key_blob).unwrap();
    assert!(matches!(unknown, HostKeyVerification::Unknown(c) if !c.is_mismatch));

    let mismatch =
        verify_host_key(&kh, "web.example", 22, "ssh-ed25519", &key_bad.key_blob).unwrap();
    assert!(matches!(
        mismatch,
        HostKeyVerification::Mismatch(c)
            if c.is_mismatch && c.previous_fingerprint == Some(sha256_fingerprint(&key_ok.key_blob))
    ));

    let revoked =
        verify_host_key(&kh, "rev.example", 22, "ssh-ed25519", &key_revoked.key_blob).unwrap();
    assert!(matches!(revoked, HostKeyVerification::Revoked(c) if c.is_mismatch));

    assert!(matches!(
        verify_host_key(&kh, "hashed.example", 2222, "ssh-ed25519", &key_ok.key_blob).unwrap(),
        HostKeyVerification::Verified { .. }
    ));
    assert!(matches!(
        verify_host_key(&kh, "hashed.example", 2222, "ssh-ed25519", &key_bad.key_blob).unwrap(),
        HostKeyVerification::Mismatch(c) if c.is_mismatch
    ));
}

#[test]
fn known_hosts_rejects_unsupported_hash_marker_and_writes_0600_atomically() {
    assert!(parse_known_hosts("|2|abc|def ssh-ed25519 AAAA\n").is_err());

    let dir = TempDir::new().unwrap();
    let kh = dir.path().join(".ssh/known_hosts");
    let key = sample_key(3);
    let fp = record_tofu_entry(&kh, "alpha.example", 22, "ssh-ed25519", &key.key_blob).unwrap();
    assert_eq!(fp, sha256_fingerprint(&key.key_blob));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&kh).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    // Refuses to overwrite with a conflicting key.
    assert!(
        record_tofu_entry(
            &kh,
            "alpha.example",
            22,
            "ssh-ed25519",
            &sample_key(4).key_blob
        )
        .is_err()
    );

    // Refuses symlink targets fail-closed.
    #[cfg(unix)]
    {
        let link = dir.path().join("known_hosts_link");
        std::os::unix::fs::symlink(&kh, &link).unwrap();
        assert!(verify_host_key(&link, "alpha.example", 22, "ssh-ed25519", &key.key_blob).is_err());
        assert!(
            record_tofu_entry(&link, "beta.example", 22, "ssh-ed25519", &key.key_blob).is_err()
        );
    }

    // @cert-authority is parsed honestly and never auto-trusted as a raw host key.
    let ca_kh = dir.path().join("ca_known_hosts");
    fs::write(
        &ca_kh,
        format!(
            "@cert-authority *.example ssh-ed25519 {}\n",
            STANDARD.encode(&key.key_blob)
        ),
    )
    .unwrap();
    assert!(matches!(
        verify_host_key(&ca_kh, "alpha.example", 22, "ssh-ed25519", &key.key_blob).unwrap(),
        HostKeyVerification::Unknown(c) if !c.is_mismatch
    ));
}

#[test]
fn builders_emit_hardened_argv_and_block_injection() {
    let cfg = parse_ssh_config(
        "Host box\n  HostName box.example\n  User alice\n  Port 2202\n  ProxyJump jump.example\n",
    )
    .unwrap();
    let host = resolve_host(&cfg, "box");
    let opts = SshInvocationOptions {
        control_path: Some(PathBuf::from("/tmp/zenpi-ctrl.sock")),
        known_hosts_path: Some(PathBuf::from("/tmp/known_hosts")),
        ..Default::default()
    };

    let ssh = build_ssh_argv(&host, &opts, Some(&["echo".into(), "a;rm -rf /".into()])).unwrap();
    assert_hardened_argv(&ssh);
    assert!(ssh.windows(2).any(|w| w == ["-p", "2202"]));
    assert!(ssh.windows(2).any(|w| w == ["-J", "jump.example"]));
    assert!(ssh.last().unwrap().contains("'a;rm -rf /'"));

    let sftp = build_sftp_argv(&host, &opts, Some(Path::new("-"))).unwrap();
    assert_hardened_argv(&sftp);
    assert!(sftp.windows(2).any(|w| w == ["-P", "2202"]));

    let headless_id = build_remote_headless_launch(
        &host,
        &opts,
        &RemoteSessionTarget::NameOrId("sess-1".to_owned()),
        Some(42),
        "zenpi",
    )
    .unwrap();
    assert_hardened_argv(&headless_id.argv);
    let remote_cmd = headless_id.argv.last().unwrap();
    assert!(!remote_cmd.contains("--from-sequence"));
    assert!(remote_cmd.contains("zenpi --mode headless -s sess-1"));
    assert_eq!(
        headless_id.resume_jsonl.as_deref(),
        Some("{\"schema_version\":2,\"type\":\"resume\",\"from_sequence\":42}\n")
    );

    let headless_path = build_remote_headless_argv(
        &host,
        &opts,
        &RemoteSessionTarget::Path("/srv/sessions/run.jsonl".to_owned()),
        "zenpi",
    )
    .unwrap();
    assert_hardened_argv(&headless_path);
    assert!(
        headless_path
            .last()
            .unwrap()
            .contains("zenpi --mode headless --session /srv/sessions/run.jsonl")
    );
    assert!(!headless_path.last().unwrap().contains("--from-sequence"));

    let pty = build_remote_pty_argv(&host, &opts, Some("/srv/app's dir")).unwrap();
    assert_hardened_argv(&pty);
    assert!(pty.contains(&"-tt".to_owned()));
    assert!(pty.last().unwrap().contains("'/srv/app'\\''s dir'"));

    assert!(
        build_remote_headless_argv(
            &host,
            &opts,
            &RemoteSessionTarget::NameOrId("-bad".to_owned()),
            "zenpi"
        )
        .is_err()
    );
    assert!(
        build_remote_headless_argv(
            &host,
            &opts,
            &RemoteSessionTarget::Path("-bad.jsonl".to_owned()),
            "zenpi"
        )
        .is_err()
    );
    let mut evil = host;
    evil.hostname = "-oProxyCommand=id".to_owned();
    assert!(build_ssh_argv(&evil, &opts, None).is_err());
}

#[test]
fn transport_tofu_accept_once_trust_save_mitm_and_sftp_flow() {
    let dir = TempDir::new().unwrap();
    let kh = dir.path().join("known_hosts");
    let cfg = parse_ssh_config("Host srv\n  HostName srv.example\n  User ops\n").unwrap();
    let mock_state = Arc::new(Mutex::new(MockState {
        presented_key: Some(sample_key(21)),
        file_bytes: b"hello sftp".to_vec(),
        ..Default::default()
    }));
    let mut transport = SshTransport::new(
        cfg,
        kh.clone(),
        Box::new(MockRunner {
            state: Arc::clone(&mock_state),
        }),
    );

    // Missing entry -> TOFU prompt, never auto-trust, known_hosts untouched.
    assert_eq!(
        transport.connect("srv").unwrap(),
        ConnectionPhase::HostKeyPrompt
    );
    let challenge = transport.pending_host_key().unwrap();
    assert!(!challenge.is_mismatch);
    assert!(!kh.exists());

    // AcceptOnce allows session without persisting to known_hosts.
    transport
        .resolve_host_key(&challenge, HostKeyDecision::AcceptOnce)
        .unwrap();
    assert_eq!(transport.phase(), ConnectionPhase::Connected);
    assert!(!kh.exists());

    // SFTP read works while connected and enforces 1 MiB cap.
    let data = transport
        .read_file("srv", "/etc/hostname", MAX_SFTP_READ_BYTES * 2)
        .unwrap();
    assert_eq!(data, b"hello sftp");
    assert_eq!(
        mock_state.lock().unwrap().sftp_reads[0].2,
        MAX_SFTP_READ_BYTES
    );
    assert_hardened_argv(&mock_state.lock().unwrap().sftp_reads[0].0);

    // SFTP list_dir parses ls -la output.
    mock_state.lock().unwrap().run_response = Some(CommandResponse {
        exit_code: 0,
        stdout: b"drwxr-xr-x 2 ops ops 4096 Dec 18 12:00 src\n-rw-r--r-- 1 ops ops 128 Dec 18 12:00 Cargo.toml\n".to_vec(),
        stderr: Vec::new(),
    });
    let entries = transport.list_dir("srv", "/srv/repo").unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries[0].is_dir && entries[0].name == "src");
    assert!(!entries[1].is_dir && entries[1].name == "Cargo.toml" && entries[1].size == Some(128));

    // Disconnect clears in-memory AcceptOnce, so next connect prompts again.
    transport.disconnect("srv").unwrap();
    assert_eq!(transport.phase(), ConnectionPhase::Disconnected);
    assert!(matches!(
        transport.read_file("srv", "/etc/hostname", 64),
        Err(RemoteSessionError::NotConnected(_))
    ));
    assert_eq!(
        transport.connect("srv").unwrap(),
        ConnectionPhase::HostKeyPrompt
    );
    let challenge2 = transport.pending_host_key().unwrap();
    mock_state.lock().unwrap().run_response = None;
    transport
        .resolve_host_key(&challenge2, HostKeyDecision::TrustAndSave)
        .unwrap();
    assert_eq!(transport.phase(), ConnectionPhase::Connected);
    assert!(kh.exists());

    // MITM key swap on retry fails closed and rejects TrustAndSave/AcceptOnce.
    mock_state.lock().unwrap().presented_key = Some(sample_key(99));
    assert!(matches!(
        transport.retry_now("srv"),
        Err(RemoteSessionError::HostKeyRejected(_))
    ));
    let mitm = transport.pending_host_key().unwrap();
    assert!(mitm.is_mismatch);
    assert!(matches!(
        transport.resolve_host_key(&mitm, HostKeyDecision::TrustAndSave),
        Err(RemoteSessionError::HostKeyRejected(_))
    ));
    assert_eq!(transport.phase(), ConnectionPhase::Failed);

    // Recovery snapshot validation roundtrip.
    let snapshot = SessionRecoverySnapshot {
        schema_version: SYNERGY_SCHEMA_VERSION,
        workspace_id: "ws-1".to_owned(),
        page_id: "pg-1".to_owned(),
        host_id: Some("srv".to_owned()),
        cwd: "/srv/repo".to_owned(),
        layout: BentoLayoutSpec::dashboard_default(),
        pty_ids: vec!["pty-1".to_owned()],
        headless_sequences: BTreeMap::new(),
        scrollback_tail: BTreeMap::new(),
        effective_profile: None,
        updated_ms: 1,
    };
    transport.resume_from_snapshot(&snapshot).unwrap();
    assert_eq!(transport.capture_recovery(), Some(snapshot));
}

#[test]
fn retry_now_fails_closed_on_pending_mitm_prompt() {
    let dir = TempDir::new().unwrap();
    let kh = dir.path().join("known_hosts");
    let cfg = parse_ssh_config("Host srv\n  HostName srv.example\n  User ops\n").unwrap();
    let orig = sample_key(1);
    record_tofu_entry(&kh, "srv.example", 22, &orig.key_type, &orig.key_blob).unwrap();
    let mock_state = Arc::new(Mutex::new(MockState {
        presented_key: Some(sample_key(2)),
        ..Default::default()
    }));
    let mut transport = SshTransport::new(
        cfg,
        kh,
        Box::new(MockRunner {
            state: Arc::clone(&mock_state),
        }),
    );
    assert!(matches!(
        transport.connect("srv"),
        Err(RemoteSessionError::HostKeyRejected(_))
    ));
    assert_eq!(transport.phase(), ConnectionPhase::HostKeyPrompt);
    let calls_before = mock_state.lock().unwrap().calls.len();
    assert!(matches!(
        transport.retry_now("srv"),
        Err(RemoteSessionError::HostKeyRejected(_))
    ));
    // Must remain in HostKeyPrompt (never Reconnecting) and skip fetch/connect.
    assert_eq!(transport.phase(), ConnectionPhase::HostKeyPrompt);
    assert!(transport.pending_host_key().unwrap().is_mismatch);
    assert_eq!(mock_state.lock().unwrap().calls.len(), calls_before);
    assert_eq!(
        transport
            .hosts()
            .into_iter()
            .find(|h| h.id == "srv")
            .unwrap()
            .phase,
        ConnectionPhase::HostKeyPrompt
    );
}

#[cfg(unix)]
#[test]
fn system_ssh_runner_drains_large_stdin_stdout_stderr_concurrently() {
    let mut runner = SystemSshRunner {
        ssh_bin: PathBuf::from("/bin/sh"),
        ..SystemSshRunner::default()
    };
    // Emit >64 KiB on both stderr and stdout while consuming >64 KiB stdin.
    let req = CommandRequest {
        program: "ssh".to_owned(),
        args: vec![
            "-c".to_owned(),
            "head -c 98304 /dev/zero >&2; head -c 98304 /dev/zero; cat >/dev/null".to_owned(),
        ],
        stdin: vec![b'x'; 96 * 1024],
    };
    let resp = runner.run(&req).unwrap();
    assert_eq!(resp.exit_code, 0);
    assert_eq!(resp.stdout.len(), 96 * 1024);
    assert_eq!(resp.stderr.len(), 64 * 1024);
}

#[cfg(unix)]
#[test]
fn known_hosts_rejects_writable_existing_dir_and_oversize_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let loose = dir.path().join("loose");
    fs::create_dir(&loose).unwrap();
    fs::set_permissions(&loose, fs::Permissions::from_mode(0o775)).unwrap();
    let kh = loose.join("known_hosts");
    let key = sample_key(5);
    assert!(record_tofu_entry(&kh, "host.example", 22, &key.key_type, &key.key_blob).is_err());

    let big_kh = dir.path().join("big_known_hosts");
    let big = vec![b'#'; MAX_KNOWN_HOSTS_BYTES + 16];
    fs::write(&big_kh, big).unwrap();
    assert!(verify_host_key(&big_kh, "host.example", 22, &key.key_type, &key.key_blob).is_err());
}

#[test]
fn discovers_ssh_config_and_zenterm_profiles_without_leaking_secrets() {
    let dir = TempDir::new().unwrap();
    let ssh_cfg_path = dir.path().join("config");
    fs::write(
        &ssh_cfg_path,
        r#"
        Host gpu-01
          HostName 10.0.1.20
          User ops
          Port 2222
          ProxyJump bastion.example:2200
          ForwardAgent yes
        Host *
          ServerAliveInterval 15
        "#,
    )
    .unwrap();

    let profile_path = dir.path().join("zenterm_hosts.json");
    fs::write(
        &profile_path,
        r#"{
          "hosts": [
            {
              "id": "gpu-01",
              "label": "GPU Lab 01",
              "alias": "gpu-01",
              "default_cwd": "/srv/models",
              "tags": ["gpu", "prod"],
              "password": "SUPER_SECRET_PASSWORD_999",
              "passphrase": "TOP_SECRET_PASSPHRASE",
              "private_key": "-----BEGIN OPENSSH PRIVATE KEY-----",
              "api_token": "sk-secret-token-12345"
            },
            {
              "id": "build-02",
              "name": "Build Node 02",
              "host": "10.0.1.30",
              "username": "ci",
              "port": 2202,
              "jump_host": "bastion.example",
              "project_path": "/work/repo"
            }
          ]
        }"#,
    )
    .unwrap();

    let fleet = RemoteFleet::from_discovery(Some(&ssh_cfg_path), Some(&profile_path), 100)
        .expect("discovery");
    assert_eq!(fleet.host_count(), 2);

    let gpu = fleet.profile("gpu-01").unwrap();
    assert_eq!(gpu.label, "GPU Lab 01");
    assert_eq!(gpu.hostname, "10.0.1.20");
    assert_eq!(gpu.port, 2222);
    assert_eq!(gpu.user.as_deref(), Some("ops"));
    assert_eq!(gpu.proxy_jump.as_deref(), Some("bastion.example:2200"));
    assert!(!gpu.resolved.forward_agent);
    assert_eq!(gpu.default_cwd.as_deref(), Some("/srv/models"));
    assert_eq!(gpu.source, HostSource::ZentermProfile);
    assert_eq!(gpu.resolved.server_alive_interval, 15);

    let build = fleet.profile("build-02").unwrap();
    assert_eq!(build.hostname, "10.0.1.30");
    assert_eq!(build.user.as_deref(), Some("ci"));
    assert_eq!(build.port, 2202);
    assert_eq!(build.default_cwd.as_deref(), Some("/work/repo"));

    // Verify zero secret leakage across debug output, summaries, and graph JSON.
    let dbg = format!("{fleet:?}");
    let summaries_json = serde_json::to_string(&fleet.fleet_summaries()).unwrap();
    let graph_json =
        String::from_utf8(to_json_bytes(&fleet.to_agent_graph_snapshot("/proj", 200)).unwrap())
            .unwrap();
    for secret in [
        "SUPER_SECRET_PASSWORD_999",
        "TOP_SECRET_PASSPHRASE",
        "OPENSSH PRIVATE KEY",
        "sk-secret-token-12345",
    ] {
        assert!(!dbg.contains(secret));
        assert!(!summaries_json.contains(secret));
        assert!(!graph_json.contains(secret));
    }
}

#[test]
fn rejects_symlink_inventory_oversize_and_option_injection() {
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("hosts.json");
    fs::write(&real, "[]").unwrap();
    #[cfg(unix)]
    {
        let link = dir.path().join("hosts-link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(load_zenterm_profiles(&link, None).is_err());
    }

    let oversize = vec![b' '; MAX_INVENTORY_BYTES + 1];
    assert!(matches!(
        parse_zenterm_profiles_bytes(&oversize, None),
        Err(FleetError::Oversize { .. })
    ));

    let injected = br#"[{"alias":"-oProxyCommand=id","hostname":"10.0.0.1"}]"#;
    assert!(parse_zenterm_profiles_bytes(injected, None).is_err());
}

#[test]
fn publishes_backoff_mitm_rtt_and_worker_edges_into_agent_graph() {
    let cfg = parse_ssh_config(
        "Host ok-host\n  HostName 10.0.0.1\n  User ops\n\
         Host retry-host\n  HostName 10.0.0.2\n  User ops\n\
         Host mitm-host\n  HostName 10.0.0.3\n  User ops\n",
    )
    .unwrap();
    let mut fleet = RemoteFleet::new(cfg).with_controller_id("master");
    fleet.register_ssh_config_hosts(0).unwrap();

    let mut jitter = ZeroJitter;
    fleet.record_connected("ok-host", Some(14), 100).unwrap();
    fleet.record_attempt_failed("retry-host", "tcp reset", 100, &mut jitter);
    fleet.record_mitm_alert("mitm-host", sample_challenge("10.0.0.3"));

    fleet
        .upsert_worker(
            RemoteWorkerNode::spawned("w-ok", "ok-host", "master")
                .with_cwd("/repo")
                .with_from_sequence(42)
                .with_session_ref("sess-ok"),
        )
        .unwrap();
    fleet
        .upsert_worker(
            RemoteWorkerNode::spawned("w-retry", "retry-host", "master")
                .with_edge_kind(AgentEdgeKind::SharedGoal),
        )
        .unwrap();
    fleet
        .upsert_worker(RemoteWorkerNode::spawned("w-mitm", "mitm-host", "master"))
        .unwrap();

    let summaries = fleet.fleet_summaries();
    assert_eq!(summaries.len(), 3);
    let ok_sum = summaries.iter().find(|s| s.id == "ok-host").unwrap();
    assert_eq!(ok_sum.phase, ConnectionPhase::Connected);
    assert_eq!(ok_sum.latency_ms, Some(14));
    assert_eq!(ok_sum.active_sessions, 1);

    let retry_sum = summaries.iter().find(|s| s.id == "retry-host").unwrap();
    assert!(matches!(
        retry_sum.phase,
        ConnectionPhase::Reconnecting { attempt: 1, .. }
    ));

    let mitm_sum = summaries.iter().find(|s| s.id == "mitm-host").unwrap();
    assert_eq!(mitm_sum.phase, ConnectionPhase::HostKeyPrompt);
    assert!(mitm_sum.last_error.as_deref().unwrap().contains("MITM"));

    // Publish into AgentGraphSnapshot v1 and validate round-trip + partitioning.
    let snap = fleet.to_agent_graph_snapshot("/proj", 500);
    let encoded = to_json_bytes(&snap).unwrap();
    let decoded = parse_agent_graph_bytes(&encoded).unwrap();
    assert_eq!(decoded, snap);

    let find = |id: &str| snap.agents.iter().find(|a| a.id == id).unwrap();
    assert_eq!(
        find("ssh-host:ok-host").runtime_mode,
        AgentRuntimeMode::RemoteSsh
    );
    assert_eq!(find("ssh-host:ok-host").status, AgentStatus::Running);
    assert_eq!(
        find("ssh-host:retry-host").status,
        AgentStatus::Disconnected
    );
    assert_eq!(find("ssh-host:mitm-host").status, AgentStatus::Red);
    assert_eq!(find("w-ok").status, AgentStatus::Running);
    assert_eq!(find("w-retry").status, AgentStatus::Disconnected);
    assert_eq!(find("w-mitm").status, AgentStatus::Red);
    assert_eq!(find("w-mitm").attention, 1);

    assert!(
        snap.edges
            .iter()
            .any(|e| e.from == "master" && e.to == "w-ok" && e.kind == AgentEdgeKind::Spawn)
    );
    assert!(
        snap.edges.iter().any(|e| e.from == "master"
            && e.to == "w-retry"
            && e.kind == AgentEdgeKind::SharedGoal)
    );
    assert!(snap.edges.iter().any(|e| {
        e.from == "ssh-host:ok-host" && e.to == "w-ok" && e.kind == AgentEdgeKind::SharedGoal
    }));

    let partitioned = partition_agent_graph(&snap);
    assert_eq!(partitioned.dag_clusters.len(), 1);
    assert!(partitioned.independent_cards.is_empty());
}

#[test]
fn step_reconnects_preserves_mitm_halt_and_sync_does_not_override_mitm() {
    let dir = TempDir::new().unwrap();
    let kh = dir.path().join("known_hosts");
    let good_key = PresentedHostKey {
        key_type: "ssh-ed25519".to_owned(),
        key_blob: vec![7u8; 32],
    };
    let bad_key = PresentedHostKey {
        key_type: "ssh-ed25519".to_owned(),
        key_blob: vec![9u8; 32],
    };
    record_tofu_entry(&kh, "10.0.0.9", 22, &good_key.key_type, &good_key.key_blob).unwrap();

    let cfg = parse_ssh_config("Host node\n  HostName 10.0.0.9\n").unwrap();
    let mut fleet = RemoteFleet::new(cfg);
    fleet.register_ssh_config_hosts(0).unwrap();

    let mut jitter = ZeroJitter;
    fleet.record_attempt_failed("node", "drop", 0, &mut jitter);
    let targets = fleet.build_reconnect_targets(&kh);
    let mut dialer = StubDialer {
        key: bad_key,
        establish_ok: true,
    };
    let outcomes = fleet.step_reconnects(&targets, 1_000, &mut jitter, &mut dialer);
    assert!(matches!(
        outcomes[0].1,
        ReconnectAttemptOutcome::HaltedMitm { .. }
    ));
    assert!(fleet.host_status("node").unwrap().mitm_alert);

    // Even if transport sync reports Connected, fail-closed MITM halt must stick.
    fleet.sync_from_transport(
        &[RemoteHostSummary {
            id: "node".to_owned(),
            alias: "node".to_owned(),
            host: "10.0.0.9".to_owned(),
            port: 22,
            user: String::new(),
            phase: ConnectionPhase::Connected,
            latency_ms: Some(5),
            active_sessions: 1,
            last_error: None,
        }],
        2_000,
    );
    assert!(fleet.host_status("node").unwrap().mitm_alert);
    assert_eq!(
        fleet
            .host_status("node")
            .unwrap()
            .to_remote_host_summary()
            .phase,
        ConnectionPhase::HostKeyPrompt
    );
}
