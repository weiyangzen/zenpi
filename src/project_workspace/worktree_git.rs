//! Bounded git worktree discovery, creation, removal, and path validation.

use std::path::{Path, PathBuf};

use super::validate_path_text;

/// Maximum number of layer-2 sub-tabs retained per project.
pub const MAX_PROJECT_SUBTABS: usize = 32;
const MAX_WORKTREE_OUTPUT_BYTES: usize = 256 * 1024;
const WORKTREE_GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// One git worktree discovered for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: std::path::PathBuf,
    pub branch: Option<String>,
    pub detached: bool,
}

fn run_git(project: &Path, args: &[&str], deadline: std::time::Instant) -> Result<String, String> {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(project).args(args).env_clear();
    for (key, value) in crate::security::child_environment() {
        command.env(key, value);
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    bounded_worktree_git(&mut command, deadline)
}

#[cfg(unix)]
fn bounded_worktree_git(
    command: &mut std::process::Command,
    deadline: std::time::Instant,
) -> Result<String, String> {
    use std::{io::Read, os::unix::process::CommandExt, process::Stdio, time::Instant};
    let expired =
        || "git deadline exceeded; filesystem outcome may require reconciliation".to_owned();
    if Instant::now() >= deadline {
        return Err(expired());
    }
    command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = crate::tools::SupervisedChild::new(command.spawn().map_err(|e| e.to_string())?);
    let mut stdout = child.child.stdout.take().ok_or("git stdout unavailable")?;
    let mut stderr = child.child.stderr.take().ok_or("git stderr unavailable")?;
    crate::tools::make_pipe_nonblocking(&stdout).map_err(|e| e.to_string())?;
    crate::tools::make_pipe_nonblocking(&stderr).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut out_eof = false;
    let mut err_eof = false;
    loop {
        if Instant::now() >= deadline {
            return Err(expired());
        }
        // Alternate bounded reads so a flooding stream cannot starve its peer
        // or the deadline. The owned group is reaped on every return path.
        for (pipe, bytes, eof) in [
            (&mut stdout as &mut dyn Read, &mut out, &mut out_eof),
            (&mut stderr as &mut dyn Read, &mut err, &mut err_eof),
        ] {
            if *eof {
                continue;
            }
            for _ in 0..8 {
                let mut chunk = [0u8; 8192];
                match pipe.read(&mut chunk) {
                    Ok(0) => {
                        *eof = true;
                        break;
                    }
                    Ok(n) => {
                        if n > MAX_WORKTREE_OUTPUT_BYTES.saturating_sub(bytes.len()) {
                            return Err("git output exceeded the bound; filesystem outcome may require reconciliation".into());
                        }
                        bytes.extend_from_slice(&chunk[..n]);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
        if out_eof
            && err_eof
            && let Some(status) = child.child.try_wait().map_err(|e| e.to_string())?
        {
            child.cleanup();
            if !status.success() {
                let reason = String::from_utf8_lossy(&err).trim().to_owned();
                return Err(if reason.is_empty() {
                    format!("git failed with {status}")
                } else {
                    reason
                });
            }
            return String::from_utf8(out).map_err(|_| "git output is not UTF-8".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[cfg(not(unix))]
fn bounded_worktree_git(
    _command: &mut std::process::Command,
    _deadline: std::time::Instant,
) -> Result<String, String> {
    Err("managed worktree Git requires Unix process containment".into())
}

/// Read-only `git worktree list` for one project.
pub fn list_worktrees(project: &Path) -> Result<Vec<WorktreeEntry>, String> {
    list_worktrees_before(project, std::time::Instant::now() + WORKTREE_GIT_TIMEOUT)
}

fn list_worktrees_before(
    project: &Path,
    deadline: std::time::Instant,
) -> Result<Vec<WorktreeEntry>, String> {
    let text = run_git(project, &["worktree", "list", "--porcelain"], deadline)?;
    let mut entries = Vec::new();
    let mut path: Option<std::path::PathBuf> = None;
    let mut detached = false;
    let mut branch: Option<String> = None;
    let flush = |path: &mut Option<std::path::PathBuf>,
                 detached: &mut bool,
                 branch: &mut Option<String>,
                 entries: &mut Vec<WorktreeEntry>| {
        if let Some(path) = path.take() {
            entries.push(WorktreeEntry {
                path,
                branch: branch.take(),
                detached: std::mem::take(detached),
            });
        }
    };
    for line in text.lines().chain(std::iter::once("")) {
        if let Some(value) = line.strip_prefix("worktree ") {
            flush(&mut path, &mut detached, &mut branch, &mut entries);
            path = Some(std::path::PathBuf::from(value));
        } else if line.strip_prefix("branch ").is_some() {
            branch = line
                .strip_prefix("branch ")
                .map(|value| value.trim_start_matches("refs/heads/").to_owned());
        } else if line == "detached" {
            detached = true;
        }
    }
    flush(&mut path, &mut detached, &mut branch, &mut entries);
    Ok(entries)
}

/// Create a new worktree at `path` on a fresh branch `branch`.
pub fn add_worktree(project: &Path, path: &Path, branch: &str) -> Result<(), String> {
    let deadline = std::time::Instant::now() + WORKTREE_GIT_TIMEOUT;
    let (project, path) = managed_worktree_path(project, path, false)?;
    if branch.is_empty()
        || branch.len() > 128
        || branch.starts_with('-')
        || branch.chars().any(char::is_control)
    {
        return Err("invalid worktree branch".into());
    }
    run_git(
        &project,
        &["check-ref-format", "--branch", branch],
        deadline,
    )?;
    let path = path.to_str().ok_or("worktree path is not utf-8")?;
    run_git(&project, &["worktree", "add", "-b", branch, path], deadline).map(|_| ())
}

/// Remove only a registered, clean, unlocked managed worktree. Never force data loss.
pub fn remove_worktree(project: &Path, path: &Path) -> Result<(), String> {
    let deadline = std::time::Instant::now() + WORKTREE_GIT_TIMEOUT;
    validate_worktree_removal_before(project, path, deadline)?;
    let (project, path) = managed_worktree_path(project, path, true)?;
    let path = path.to_str().ok_or("worktree path is not utf-8")?;
    run_git(&project, &["worktree", "remove", "--", path], deadline).map(|_| ())
}

pub fn validate_worktree_removal(project: &Path, path: &Path) -> Result<(), String> {
    validate_worktree_removal_before(
        project,
        path,
        std::time::Instant::now() + WORKTREE_GIT_TIMEOUT,
    )
}

fn validate_worktree_removal_before(
    project: &Path,
    path: &Path,
    deadline: std::time::Instant,
) -> Result<(), String> {
    validate_registered_worktree_before(project, path, deadline)?;
    // Git's normal cleanliness check may ignore ignored files; retain those too.
    if !run_git(
        path,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignored",
        ],
        deadline,
    )?
    .trim()
    .is_empty()
    {
        return Err("worktree contains modified, staged, untracked or ignored files".into());
    }
    Ok(())
}

#[cfg(feature = "remote")]
pub(super) fn validate_registered_worktree(project: &Path, path: &Path) -> Result<(), String> {
    validate_registered_worktree_before(
        project,
        path,
        std::time::Instant::now() + WORKTREE_GIT_TIMEOUT,
    )
}

fn validate_registered_worktree_before(
    project: &Path,
    path: &Path,
    deadline: std::time::Instant,
) -> Result<(), String> {
    let (project, path) = managed_worktree_path(project, path, true)?;
    if !list_worktrees_before(&project, deadline)?
        .iter()
        .any(|entry| entry.path == path)
    {
        return Err("directory is not a registered project worktree".into());
    }
    let project_common = run_git(
        &project,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        deadline,
    )?;
    let target_common = run_git(
        &path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        deadline,
    )?;
    if Path::new(project_common.trim())
        .canonicalize()
        .map_err(|e| e.to_string())?
        != Path::new(target_common.trim())
            .canonicalize()
            .map_err(|e| e.to_string())?
    {
        return Err("worktree belongs to another repository".into());
    }
    Ok(())
}

pub(super) fn managed_worktree_path(
    project: &Path,
    path: &Path,
    must_exist: bool,
) -> Result<(PathBuf, PathBuf), String> {
    let original_project = project;
    let project = project.canonicalize().map_err(|e| e.to_string())?;
    let path = if let Ok(relative) = path.strip_prefix(original_project) {
        project.join(relative)
    } else {
        path.to_path_buf()
    };
    validate_path_text(&project).map_err(|e| e.to_string())?;
    validate_path_text(&path).map_err(|e| e.to_string())?;
    let parent = project.join(".zenpi-worktrees");
    if !path.is_absolute()
        || path.parent() != Some(parent.as_path())
        || path.components().any(|value| {
            matches!(
                value,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| name.is_empty() || name.len() > 128 || name.starts_with('-'))
    {
        return Err("worktree path must be a direct child of the managed project directory".into());
    }
    let metadata = std::fs::symlink_metadata(&parent).map_err(|e| e.to_string())?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || parent.canonicalize().map_err(|e| e.to_string())? != parent
    {
        return Err("managed worktree directory must not be a symlink".into());
    }
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if !must_exist {
                return Err("worktree destination already exists".into());
            }
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || path.canonicalize().map_err(|e| e.to_string())? != path
            {
                return Err("worktree root must be a canonical directory, not a symlink".into());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !must_exist => {}
        Err(error) => return Err(error.to_string()),
    }
    Ok((project, path))
}

#[cfg(all(test, unix))]
mod worktree_git_tests {
    use super::*;
    use std::{
        process::Command,
        time::{Duration, Instant},
    };

    fn shell(script: &str, timeout: Duration) -> Result<String, String> {
        bounded_worktree_git(
            Command::new("/bin/sh").args(["-c", script]),
            Instant::now() + timeout,
        )
    }

    #[test]
    fn worktree_git_preserves_output_and_failure_reason() {
        assert_eq!(
            shell("printf 'one\\ntwo\\n'", Duration::from_secs(2)).unwrap(),
            "one\ntwo\n"
        );
        assert_eq!(
            shell("printf refused >&2; exit 7", Duration::from_secs(2)).unwrap_err(),
            "refused"
        );
        assert!(
            shell("exit 9", Duration::from_secs(2))
                .unwrap_err()
                .contains("git failed")
        );
        assert!(
            shell("printf '\\377'", Duration::from_secs(2))
                .unwrap_err()
                .contains("UTF-8")
        );
    }

    #[test]
    fn worktree_git_enforces_both_stream_limits_before_allocation() {
        for redirect in ["", " >&2"] {
            let script = format!(
                "head -c {} /dev/zero{redirect}",
                MAX_WORKTREE_OUTPUT_BYTES + 1
            );
            assert!(
                shell(&script, Duration::from_secs(2))
                    .unwrap_err()
                    .contains("output exceeded")
            );
        }
        let script = format!("head -c {} /dev/zero", MAX_WORKTREE_OUTPUT_BYTES);
        assert_eq!(
            shell(&script, Duration::from_secs(2)).unwrap().len(),
            MAX_WORKTREE_OUTPUT_BYTES
        );
    }

    #[test]
    fn worktree_git_drains_both_pipes_without_deadlock() {
        let script = "i=0; while [ $i -lt 4000 ]; do printf abcdefghijklmnop; printf ABCDEFGHIJKLMNOP >&2; i=$((i+1)); done";
        assert_eq!(
            shell(script, Duration::from_secs(3)).unwrap(),
            "abcdefghijklmnop".repeat(4000)
        );
    }

    #[test]
    fn worktree_git_deadline_covers_silent_child_and_inherited_pipe() {
        for script in ["sleep 30", "sleep 30 & exit 0"] {
            let started = Instant::now();
            assert!(
                shell(script, Duration::from_millis(150))
                    .unwrap_err()
                    .contains("deadline exceeded")
            );
            assert!(started.elapsed() < Duration::from_secs(2));
        }
    }

    #[test]
    fn worktree_git_expired_deadline_does_not_spawn() {
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("spawned");
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "touch \"$1\"", "fixture"]).arg(&marker);
        assert!(
            bounded_worktree_git(&mut command, Instant::now())
                .unwrap_err()
                .contains("deadline exceeded")
        );
        assert!(!marker.exists());
    }

    #[test]
    fn worktree_git_reaps_leader_and_terminates_descendants() {
        let temp = tempfile::tempdir().unwrap();
        for script in [
            "echo $$ > \"$1/leader\"; (trap '' TERM; sleep 30) & echo $! > \"$1/descendant\"; wait",
            "echo $$ > \"$1/leader\"; (trap '' TERM; sleep 30) >/dev/null 2>&1 & echo $! > \"$1/descendant\"; printf ok",
        ] {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script, "fixture"]).arg(temp.path());
            let _ = bounded_worktree_git(&mut command, Instant::now() + Duration::from_millis(250));
            for name in ["leader", "descendant"] {
                let pid: i32 = std::fs::read_to_string(temp.path().join(name))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                let until = Instant::now() + Duration::from_secs(2);
                loop {
                    let exists = unsafe { libc::kill(pid, 0) } == 0;
                    // Linux can retain a killed orphan as an init-owned zombie.
                    let zombie =
                        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|text| {
                            text.rsplit_once(") ")
                                .is_some_and(|(_, fields)| fields.starts_with('Z'))
                        });
                    if !exists || zombie {
                        break;
                    }
                    assert!(
                        Instant::now() < until,
                        "owned {name} {pid} is still running"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
}
