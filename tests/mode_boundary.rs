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

#[test]
fn platform_and_sibling_leaf_rust_import_boundaries_hold() {
    use std::path::{Path, PathBuf};

    fn walk_rs(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    walk_rs(&p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut violations = Vec::new();
    let allowlist = ["src/core/cli.rs"];

    for rel in [
        "src/synergy",
        "src/slab",
        "src/core",
        "src/worktree",
        "src/protocols",
    ] {
        let mut files = Vec::new();
        walk_rs(&root.join(rel), &mut files);
        for rs in files {
            let rel_path = rs
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if allowlist.contains(&rel_path.as_str()) {
                continue;
            }
            let text = std::fs::read_to_string(&rs).unwrap();
            for (idx, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                if code.contains("crate::tui")
                    || code.contains("zenpi::tui")
                    || code.contains("crate::ssh")
                    || code.contains("zenpi::ssh")
                {
                    violations.push(format!("{rel_path}:{}: {code}", idx + 1));
                }
            }
        }
    }
    for rel in ["src/session.rs", "src/session_tree.rs"] {
        let text = std::fs::read_to_string(root.join(rel)).unwrap();
        for (idx, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            if code.contains("crate::tui")
                || code.contains("zenpi::tui")
                || code.contains("crate::ssh")
                || code.contains("zenpi::ssh")
            {
                violations.push(format!("{rel}:{}: {code}", idx + 1));
            }
        }
    }
    let mut tui_files = Vec::new();
    walk_rs(&root.join("src/tui"), &mut tui_files);
    for rs in tui_files {
        let rel_path = rs.strip_prefix(root).unwrap().to_string_lossy();
        let text = std::fs::read_to_string(&rs).unwrap();
        for (idx, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            if code.contains("crate::ssh") || code.contains("zenpi::ssh") {
                violations.push(format!("tui->ssh {rel_path}:{}: {code}", idx + 1));
            }
        }
    }
    let mut ssh_files = Vec::new();
    walk_rs(&root.join("src/ssh"), &mut ssh_files);
    for rs in ssh_files {
        let rel_path = rs.strip_prefix(root).unwrap().to_string_lossy();
        let text = std::fs::read_to_string(&rs).unwrap();
        for (idx, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            if code.contains("crate::tui") || code.contains("zenpi::tui") {
                violations.push(format!("ssh->tui {rel_path}:{}: {code}", idx + 1));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Rust import boundary violations found:\n{}",
        violations.join("\n")
    );
}
