//! Bounded background shell task supervisor (`ZPP-029`, Issue `#29` P1-9).
//!
//! Lives outside `Mutex<Agent>` (`Arc<BgTaskManager>`) so headless `task_output`
//! and `task_stop` commands inspect/terminate background tasks immediately even
//! while an active LLM turn holds `Mutex<Agent>`.
//!
//! Guarantees:
//! - Bounded output retention per stream (`max_output_bytes`, default 512 KiB).
//! - Process-group isolation (`setpgid` / `killpg` on Unix; `Win32JobObject` on Windows).
//! - Automatic process-tree cleanup on `stop_task` and on `Drop` (zero orphans).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const DEFAULT_BG_MAX_TASKS: usize = 32;
pub const DEFAULT_BG_OUTPUT_CAP_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BgTaskStatus {
    Running,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BgTaskInfo {
    pub task_id: String,
    pub command: String,
    pub cwd: String,
    pub status: BgTaskStatus,
    pub exit_code: Option<i32>,
    pub started_at_ms: u64,
    pub completed_at_ms: Option<u64>,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BgTaskOutput {
    pub info: BgTaskInfo,
    pub stdout_chunk: String,
    pub stderr_chunk: String,
    pub next_stdout_offset: usize,
    pub next_stderr_offset: usize,
}

struct BgTaskInner {
    task_id: String,
    command: String,
    cwd: String,
    started_at_ms: u64,
    completed_at_ms: Option<u64>,
    status: BgTaskStatus,
    exit_code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdout_truncated: bool,
    stderr_truncated: bool,
    pid: u32,
    #[cfg(windows)]
    job: Option<crate::win32::Win32JobObject>,
}

struct BgTaskEntry {
    inner: Arc<Mutex<BgTaskInner>>,
    stop_flag: Arc<AtomicBool>,
}

/// Thread-safe supervisor for `run_command` with `run_in_background: true`.
pub struct BgTaskManager {
    next_id: AtomicU64,
    max_tasks: usize,
    output_cap: usize,
    tasks: Mutex<BTreeMap<String, BgTaskEntry>>,
}

impl Default for BgTaskManager {
    fn default() -> Self {
        Self::new(DEFAULT_BG_MAX_TASKS, DEFAULT_BG_OUTPUT_CAP_BYTES)
    }
}

impl std::fmt::Debug for BgTaskManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.tasks.lock().map(|t| t.len()).unwrap_or(0);
        f.debug_struct("BgTaskManager")
            .field("active_entries", &count)
            .field("max_tasks", &self.max_tasks)
            .finish()
    }
}

impl Drop for BgTaskManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn terminate_process_tree(pid: u32) {
    #[cfg(unix)]
    {
        let pgid = -(pid as i32);
        // SAFETY: sending SIGTERM/SIGKILL to our own child process group created with setsid/setpgid.
        unsafe {
            libc::kill(pgid, libc::SIGTERM);
        }
        thread::sleep(std::time::Duration::from_millis(25));
        unsafe {
            libc::kill(pgid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

fn snapshot_info(inner: &BgTaskInner) -> BgTaskInfo {
    BgTaskInfo {
        task_id: inner.task_id.clone(),
        command: inner.command.clone(),
        cwd: inner.cwd.clone(),
        status: inner.status,
        exit_code: inner.exit_code,
        started_at_ms: inner.started_at_ms,
        completed_at_ms: inner.completed_at_ms,
        stdout_bytes: inner.stdout.len(),
        stderr_bytes: inner.stderr.len(),
        stdout_truncated: inner.stdout_truncated,
        stderr_truncated: inner.stderr_truncated,
    }
}

impl BgTaskManager {
    pub fn new(max_tasks: usize, output_cap: usize) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            max_tasks: max_tasks.max(1),
            output_cap: output_cap.max(4096),
            tasks: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn spawn_background(&self, command: &str, cwd: PathBuf) -> Result<BgTaskInfo, String> {
        if command.trim().is_empty() || command.as_bytes().contains(&0) {
            return Err("background command is empty or contains NUL".into());
        }
        {
            let guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            let running = guard
                .values()
                .filter(|e| {
                    e.inner
                        .lock()
                        .map(|i| i.status == BgTaskStatus::Running)
                        .unwrap_or(false)
                })
                .count();
            if running >= self.max_tasks {
                return Err(format!(
                    "background task limit ({}) reached",
                    self.max_tasks
                ));
            }
        }

        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let task_id = format!("bgtask-{seq}");
        let mut cmd = build_shell_command(command, &cwd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: `setsid()` is async-signal-safe and isolates child into its own process group.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }

        let mut child: Child = cmd
            .spawn()
            .map_err(|e| format!("spawn background task `{task_id}`: {e}"))?;
        let pid = child.id();

        #[cfg(windows)]
        let job = {
            let j = crate::win32::Win32JobObject::new_kill_on_close()
                .map_err(|e| format!("create Win32 job object: {e}"))?;
            let _ = j.assign_child(&child);
            Some(j)
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let started_at_ms = now_ms();
        let inner = Arc::new(Mutex::new(BgTaskInner {
            task_id: task_id.clone(),
            command: command.to_owned(),
            cwd: cwd.display().to_string(),
            started_at_ms,
            completed_at_ms: None,
            status: BgTaskStatus::Running,
            exit_code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            pid,
            #[cfg(windows)]
            job,
        }));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let info = snapshot_info(&inner.lock().unwrap_or_else(|e| e.into_inner()));

        let cap = self.output_cap;
        if let Some(mut out_pipe) = stdout {
            let inner_out = Arc::clone(&inner);
            let _ = thread::Builder::new()
                .name(format!("zenpi-bg-out-{seq}"))
                .spawn(move || {
                    let mut buf = [0u8; 8192];
                    while let Ok(n) = out_pipe.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        let mut st = inner_out.lock().unwrap_or_else(|e| e.into_inner());
                        let rem = cap.saturating_sub(st.stdout.len());
                        if n <= rem {
                            st.stdout.extend_from_slice(&buf[..n]);
                        } else {
                            st.stdout.extend_from_slice(&buf[..rem]);
                            st.stdout_truncated = true;
                        }
                    }
                });
        }
        if let Some(mut err_pipe) = stderr {
            let inner_err = Arc::clone(&inner);
            let _ = thread::Builder::new()
                .name(format!("zenpi-bg-err-{seq}"))
                .spawn(move || {
                    let mut buf = [0u8; 8192];
                    while let Ok(n) = err_pipe.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        let mut st = inner_err.lock().unwrap_or_else(|e| e.into_inner());
                        let rem = cap.saturating_sub(st.stderr.len());
                        if n <= rem {
                            st.stderr.extend_from_slice(&buf[..n]);
                        } else {
                            st.stderr.extend_from_slice(&buf[..rem]);
                            st.stderr_truncated = true;
                        }
                    }
                });
        }

        let inner_wait = Arc::clone(&inner);
        let stop_wait = Arc::clone(&stop_flag);
        let _ = thread::Builder::new()
            .name(format!("zenpi-bg-wait-{seq}"))
            .spawn(move || {
                let status = child.wait().ok();
                let exit_code = status.and_then(|s| s.code());
                let stopped = stop_wait.load(Ordering::Acquire);
                let mut st = inner_wait.lock().unwrap_or_else(|e| e.into_inner());
                st.exit_code = exit_code;
                st.completed_at_ms = Some(now_ms());
                st.status = if stopped {
                    BgTaskStatus::Stopped
                } else if exit_code == Some(0) {
                    BgTaskStatus::Completed
                } else {
                    BgTaskStatus::Failed
                };
            });

        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(task_id, BgTaskEntry { inner, stop_flag });
        Ok(info)
    }

    pub fn read_output(
        &self,
        task_id: &str,
        stdout_offset: usize,
        stderr_offset: usize,
    ) -> Result<BgTaskOutput, String> {
        let entry_inner = {
            let guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .get(task_id)
                .ok_or_else(|| format!("unknown background task `{task_id}`"))?;
            Arc::clone(&entry.inner)
        };
        let st = entry_inner.lock().unwrap_or_else(|e| e.into_inner());
        let out_start = stdout_offset.min(st.stdout.len());
        let err_start = stderr_offset.min(st.stderr.len());
        let stdout_chunk = String::from_utf8_lossy(&st.stdout[out_start..]).into_owned();
        let stderr_chunk = String::from_utf8_lossy(&st.stderr[err_start..]).into_owned();
        Ok(BgTaskOutput {
            info: snapshot_info(&st),
            stdout_chunk,
            stderr_chunk,
            next_stdout_offset: st.stdout.len(),
            next_stderr_offset: st.stderr.len(),
        })
    }

    pub fn stop_task(&self, task_id: &str) -> Result<BgTaskInfo, String> {
        let (entry_inner, stop_flag) = {
            let guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .get(task_id)
                .ok_or_else(|| format!("unknown background task `{task_id}`"))?;
            (Arc::clone(&entry.inner), Arc::clone(&entry.stop_flag))
        };
        stop_flag.store(true, Ordering::Release);
        let pid = {
            let mut st = entry_inner.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(windows)]
            if let Some(job) = st.job.as_ref() {
                job.terminate(1);
            }
            if st.status == BgTaskStatus::Running {
                st.status = BgTaskStatus::Stopped;
                st.completed_at_ms = Some(now_ms());
            }
            st.pid
        };
        terminate_process_tree(pid);
        let st = entry_inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(snapshot_info(&st))
    }

    pub fn list_tasks(&self) -> Vec<BgTaskInfo> {
        let guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .values()
            .map(|e| snapshot_info(&e.inner.lock().unwrap_or_else(|p| p.into_inner())))
            .collect()
    }

    pub fn stop_all(&self) {
        let ids: Vec<String> = self
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
        for id in ids {
            let _ = self.stop_task(&id);
        }
    }
}

fn build_shell_command(command: &str, cwd: &PathBuf) -> Command {
    #[cfg(unix)]
    {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(command).current_dir(cwd);
        cmd
    }
    #[cfg(windows)]
    {
        let pref = std::env::var("ZENPI_WINDOWS_SHELL").ok();
        let comspec = std::env::var("ComSpec").ok();
        let git_bash = crate::win32::discover_git_bash();
        let inv = crate::win32::resolve_windows_shell(
            command,
            pref.as_deref(),
            comspec.as_deref(),
            None,
            git_bash.as_deref(),
        );
        let mut cmd = Command::new(&inv.program);
        cmd.args(&inv.args).current_dir(cwd);
        cmd
    }
}
