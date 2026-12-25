use std::process::Command;
use tempfile::tempdir;
use zenpi::core::{RunMode, parse_args};

#[test]
fn parser_has_exactly_three_modes() {
    assert!(matches!(parse_args(["--mode", "tui"]), Ok(options) if options.mode == RunMode::Tui));
    assert!(matches!(parse_args(["--mode", "solo"]), Ok(options) if options.mode == RunMode::Solo));
    assert!(matches!(parse_args(["--solo"]), Ok(options) if options.mode == RunMode::Solo));
    assert!(
        matches!(parse_args(["--mode", "headless"]), Ok(options) if options.mode == RunMode::Headless)
    );
    assert!(parse_args(["--solo=1"]).is_err());
    for mode in ["print", "json", "rpc", "server", "daemon", "other"] {
        assert!(parse_args(["--mode", mode]).is_err(), "accepted {mode}");
    }
}

#[test]
fn executable_rejects_mode_before_session_creation() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("must-not-exist.jsonl");
    let result = Command::new(env!("CARGO_BIN_EXE_zenpi"))
        .args(["--mode", "rpc", "--session"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!path.exists());
}

#[test]
fn solo_mode_fails_closed_without_tty_before_session_creation() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("solo-no-tty.jsonl");
    let result = Command::new(env!("CARGO_BIN_EXE_zenpi"))
        .args(["--solo", "--session"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("--mode headless") || stderr.contains("TTY"),
        "expected fail-closed TTY diagnostic recommending --mode headless, got: {stderr}"
    );
    assert!(
        !path.exists(),
        "non-TTY --solo must fail BEFORE creating any session journal"
    );
}
