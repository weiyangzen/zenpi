//! Windows native ABI contracts, shell resolution, `--version`, enriched
//! `config doctor --json`, and CLI flag parsing tests (`ZPP-025`, `ZPP-030`).

use std::process::Command;

use zenpi::core::{CliOptions, RunMode, parse_args};
use zenpi::win32::{
    JOB_OBJECT_CONTAINMENT_FLAGS, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JobObjectExtendedLimitInformation,
    LOCK_SENTINEL_OFFSET_HIGH, LOCK_SENTINEL_OFFSET_LOW, Overlapped, WindowsShellKind,
    discover_pwsh_in, platform_descriptor, resolve_windows_shell,
};

#[test]
fn win32_abi_constants_and_shell_resolution() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        std::mem::size_of::<JobObjectExtendedLimitInformation>(),
        144
    );
    #[cfg(target_pointer_width = "32")]
    assert_eq!(
        std::mem::size_of::<JobObjectExtendedLimitInformation>(),
        112
    );

    assert_eq!(LOCK_SENTINEL_OFFSET_LOW, 0xFFFF_FFFE);
    assert_eq!(LOCK_SENTINEL_OFFSET_HIGH, 0x7FFF_FFFF);
    let ov = Overlapped::sentinel();
    assert_eq!(ov.offset, 0xFFFF_FFFE);
    assert_eq!(ov.offset_high, 0x7FFF_FFFF);

    assert_eq!(
        JOB_OBJECT_CONTAINMENT_FLAGS,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK
    );
    assert_eq!(JOB_OBJECT_CONTAINMENT_FLAGS, 0x2800);

    // Default resolves PowerShell
    let ps = resolve_windows_shell(
        "echo hi",
        None,
        Some(r"C:\Windows\System32\cmd.exe"),
        None,
        None,
    );
    assert_eq!(ps.kind, WindowsShellKind::PowerShell);
    assert_eq!(ps.program, "powershell.exe");
    assert_eq!(
        ps.args,
        vec!["-NoProfile", "-NonInteractive", "-Command", "echo hi"]
    );

    // Explicit cmd.exe uses ComSpec
    let cmd = resolve_windows_shell(
        "dir",
        Some("cmd"),
        Some(r"C:\Windows\System32\cmd.exe"),
        None,
        None,
    );
    assert_eq!(cmd.kind, WindowsShellKind::Cmd);
    assert_eq!(cmd.program, r"C:\Windows\System32\cmd.exe");
    assert_eq!(cmd.args, vec!["/C", "dir"]);

    // Explicit git-bash uses bash.exe -lc
    let bash = resolve_windows_shell(
        "ls -la",
        Some("git-bash"),
        None,
        None,
        Some(r"C:\Program Files\Git\bin\bash.exe"),
    );
    assert_eq!(bash.kind, WindowsShellKind::GitBash);
    assert_eq!(bash.program, r"C:\Program Files\Git\bin\bash.exe");
    assert_eq!(bash.args, vec!["-lc", "ls -la"]);

    // PowerShell 7 discovery prefers PATH `pwsh.exe` and wires into `resolve_windows_shell`
    let pwsh_dir = tempfile::tempdir().expect("pwsh tmp");
    let fake_pwsh = pwsh_dir.path().join("pwsh.exe");
    std::fs::write(&fake_pwsh, b"").expect("create fake pwsh.exe");
    let found = discover_pwsh_in(Some(pwsh_dir.path().to_str().unwrap()), &[])
        .expect("discover pwsh.exe in PATH");
    assert_eq!(found, fake_pwsh.to_string_lossy());
    let ps7 = resolve_windows_shell("echo 7", None, None, Some(&found), None);
    assert_eq!(ps7.kind, WindowsShellKind::PowerShell);
    assert_eq!(ps7.program, found);

    let desc = platform_descriptor();
    assert_eq!(desc["windows_native_support"], true);
    assert!(!desc["os"].as_str().unwrap_or_default().is_empty());
}

#[test]
fn cli_v67_flags_version_and_enriched_doctor_json() {
    let opts: CliOptions = parse_args([
        "--headless",
        "--auto-resume",
        "--slim-events",
        "--no-usage-ledger",
        "--max-resident-sessions",
        "12",
    ])
    .expect("parse v6.7 CLI flags");
    assert_eq!(opts.mode, RunMode::Headless);
    assert!(opts.auto_resume);
    assert!(opts.continue_last);
    assert!(opts.slim_events);
    assert!(opts.no_usage_ledger);
    assert_eq!(opts.max_resident_sessions, Some(12));

    let ver_opts = parse_args(["--version"]).expect("parse --version");
    assert!(ver_opts.version);
    assert!(parse_args(["-V"]).expect("parse -V").version);
    assert!(parse_args(["--max-resident-sessions", "0"]).is_err());
    assert!(parse_args(["--max-resident-sessions", "999"]).is_err());

    let bin = env!("CARGO_BIN_EXE_zenpi");
    let ver_out = Command::new(bin)
        .arg("--version")
        .output()
        .expect("run --version");
    assert!(ver_out.status.success());
    let ver_str = String::from_utf8_lossy(&ver_out.stdout);
    assert!(
        ver_str.starts_with("zenpi "),
        "unexpected --version output: {ver_str}"
    );

    // Enriched `config doctor --json` always prints version/platform/protocol_version/capabilities
    // while keeping non-zero exit when isolated ZENPI_HOME has no disk credentials.
    let tmp = tempfile::tempdir().expect("tempdir");
    let doc_out = Command::new(bin)
        .args(["config", "doctor", "--json"])
        .env("HOME", tmp.path())
        .env("ZENPI_HOME", tmp.path().join(".zenpi"))
        .env_remove("ZENPI_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("ZENPI_BASE_URL")
        .env_remove("ZENPI_MODEL")
        .output()
        .expect("run config doctor --json");
    assert!(
        !doc_out.status.success(),
        "unconfigured doctor must preserve non-zero exit contract"
    );
    let parsed: serde_json::Value = serde_json::from_slice(&doc_out.stdout)
        .expect("doctor --json must always output valid JSON");
    assert_eq!(parsed["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(parsed["protocol_version"], 2);
    assert_eq!(
        parsed["supported_protocol_versions"],
        serde_json::json!([1, 2])
    );
    assert_eq!(parsed["platform"]["windows_native_support"], true);
    assert_eq!(parsed["capabilities"]["dynamic_configure"], true);
    assert_eq!(parsed["capabilities"]["host_tool_bridge"], true);
    assert_eq!(parsed["capabilities"]["usage_ledger_pi_v3"], true);
    assert_eq!(parsed["capabilities"]["windows_native"], true);
}
