//! Zero-crate Windows native FFI layer (`ZPP-025`, Issue `#29` P0-1).
//!
//! Uses only raw `kernel32` and `ws2_32` Win32 ABI declarations (matching
//! `src/session.rs::windows_file_identity`) so `Cargo.toml` adds zero new crates:
//! - `LockFileEx`/`UnlockFileEx` high sentinel (`0x7FFF_FFFF_FFFF_FFFE`, 1 byte)
//!   so Windows mandatory byte-range locks never block read-only `verify()`/`inspect`.
//! - Win32 Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK`
//!   = `0x2800`) with compile-time `size_of` layout assertions (`144` B on 64-bit, `112` B on 32-bit).
//! - Non-blocking `PeekNamedPipe` streaming drain + `ws2_32::select` socket wait.
//! - Native PowerShell / `cmd.exe` (`ComSpec`) / Git Bash shell resolution.

use std::path::Path;

/// High-offset 1-byte lock sentinel (`0x7FFF_FFFF_FFFF_FFFE`), well above any
/// real journal bytes so concurrent read-only verification/inspection never
/// hits Windows `ERROR_LOCK_VIOLATION`.
pub const LOCK_SENTINEL_OFFSET_LOW: u32 = 0xFFFF_FFFE;
pub const LOCK_SENTINEL_OFFSET_HIGH: u32 = 0x7FFF_FFFF;

pub const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
pub const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
pub const ERROR_LOCK_VIOLATION: i32 = 33;

pub const JOB_OBJECT_LIMIT_BREAKAWAY_OK: u32 = 0x0000_0800;
pub const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
pub const JOB_OBJECT_CONTAINMENT_FLAGS: u32 =
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
pub const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Overlapped {
    pub internal: usize,
    pub internal_high: usize,
    pub offset: u32,
    pub offset_high: u32,
    pub h_event: *mut std::ffi::c_void,
}

impl Overlapped {
    pub const fn sentinel() -> Self {
        Self {
            internal: 0,
            internal_high: 0,
            offset: LOCK_SENTINEL_OFFSET_LOW,
            offset_high: LOCK_SENTINEL_OFFSET_HIGH,
            h_event: std::ptr::null_mut(),
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct JobObjectBasicLimitInformation {
    pub per_process_user_time_limit: i64,
    pub per_job_user_time_limit: i64,
    pub limit_flags: u32,
    pub minimum_working_set_size: usize,
    pub maximum_working_set_size: usize,
    pub active_process_limit: u32,
    pub affinity: usize,
    pub priority_class: u32,
    pub scheduling_class: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct IoCounters {
    pub read_operation_count: u64,
    pub write_operation_count: u64,
    pub other_operation_count: u64,
    pub read_transfer_count: u64,
    pub write_transfer_count: u64,
    pub other_transfer_count: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct JobObjectExtendedLimitInformation {
    pub basic_limit_information: JobObjectBasicLimitInformation,
    pub io_info: IoCounters,
    pub process_memory_limit: usize,
    pub job_memory_limit: usize,
    pub peak_process_memory_used: usize,
    pub peak_job_memory_used: usize,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<JobObjectExtendedLimitInformation>() == 144);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<JobObjectExtendedLimitInformation>() == 112);

/// Shell family selected for Windows `run_command` execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsShellKind {
    PowerShell,
    Cmd,
    GitBash,
}

/// Resolved executable + argv for a Windows command invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsShellInvocation {
    pub kind: WindowsShellKind,
    pub program: String,
    pub args: Vec<String>,
}

/// Deterministic Windows shell resolver supporting PowerShell (`pwsh` /
/// `powershell.exe`), `cmd.exe` (`ComSpec`), and Git Bash (`bash.exe`).
///
/// Precedence:
/// 1. Explicit `ZENPI_WINDOWS_SHELL` override (`git-bash`, `cmd`, `powershell`, `pwsh`).
/// 2. PowerShell (`pwsh` if available, else `powershell.exe`) for POSIX-like pipelines & quoting.
/// 3. `ComSpec` (`cmd.exe /C`) fallback when PowerShell is disabled.
pub fn resolve_windows_shell(
    command: &str,
    preferred: Option<&str>,
    comspec: Option<&str>,
    pwsh_path: Option<&str>,
    git_bash_path: Option<&str>,
) -> WindowsShellInvocation {
    let pref = preferred
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(pref.as_str(), "git-bash" | "bash" | "gitbash")
        && let Some(bash) = git_bash_path.filter(|s| !s.trim().is_empty())
    {
        return WindowsShellInvocation {
            kind: WindowsShellKind::GitBash,
            program: bash.to_owned(),
            args: vec!["-lc".to_owned(), command.to_owned()],
        };
    }
    if matches!(pref.as_str(), "cmd" | "cmd.exe") {
        let cmd = comspec
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("cmd.exe");
        return WindowsShellInvocation {
            kind: WindowsShellKind::Cmd,
            program: cmd.to_owned(),
            args: vec!["/C".to_owned(), command.to_owned()],
        };
    }
    if matches!(pref.as_str(), "" | "powershell" | "pwsh") {
        let ps = pwsh_path
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("powershell.exe");
        return WindowsShellInvocation {
            kind: WindowsShellKind::PowerShell,
            program: ps.to_owned(),
            args: vec![
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                command.to_owned(),
            ],
        };
    }
    let cmd = comspec
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("cmd.exe");
    WindowsShellInvocation {
        kind: WindowsShellKind::Cmd,
        program: cmd.to_owned(),
        args: vec!["/C".to_owned(), command.to_owned()],
    }
}

/// Detect PowerShell 7 (`pwsh.exe`) on Windows without shelling out, checking
/// `PATH` entries first and then standard installation directories.
pub fn discover_pwsh_in(path_env: Option<&str>, fallback_paths: &[&str]) -> Option<String> {
    if let Some(raw_path) = path_env {
        for dir in std::env::split_paths(raw_path) {
            for bin_name in ["pwsh.exe", "pwsh"] {
                let candidate = dir.join(bin_name);
                if candidate.is_file() {
                    return Some(candidate.to_string_lossy().into_owned());
                }
            }
        }
    }
    for candidate in fallback_paths {
        if Path::new(candidate).is_file() {
            return Some((*candidate).to_owned());
        }
    }
    None
}

/// Detect standard PowerShell 7 (`pwsh.exe`) path on Windows without shelling out.
pub fn discover_pwsh() -> Option<String> {
    let path_env = std::env::var("PATH").ok();
    discover_pwsh_in(
        path_env.as_deref(),
        &[
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\Program Files (x86)\PowerShell\7\pwsh.exe",
        ],
    )
}

/// Detect standard Git Bash installation path on Windows without shelling out.
pub fn discover_git_bash() -> Option<String> {
    for candidate in [
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files\Git\usr\bin\bash.exe",
        r"C:\Program Files (x86)\Git\bin\bash.exe",
    ] {
        if Path::new(candidate).is_file() {
            return Some(candidate.to_owned());
        }
    }
    None
}

/// Cross-platform helper reporting current target OS/arch metadata for
/// `zenpi config doctor --json` and `--version`.
pub fn platform_descriptor() -> serde_json::Value {
    serde_json::json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "family": std::env::consts::FAMILY,
        "windows_native_support": true,
    })
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LockFileEx(
            h_file: RawHandle,
            dw_flags: u32,
            dw_reserved: u32,
            n_number_of_bytes_to_lock_low: u32,
            n_number_of_bytes_to_lock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
        fn UnlockFileEx(
            h_file: RawHandle,
            dw_reserved: u32,
            n_number_of_bytes_to_unlock_low: u32,
            n_number_of_bytes_to_unlock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
        fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> RawHandle;
        fn SetInformationJobObject(
            h_job: RawHandle,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: RawHandle, h_process: RawHandle) -> i32;
        fn TerminateJobObject(h_job: RawHandle, u_exit_code: u32) -> i32;
        fn CloseHandle(h_object: RawHandle) -> i32;
        fn PeekNamedPipe(
            h_named_pipe: RawHandle,
            lp_buffer: *mut c_void,
            n_buffer_size: u32,
            lp_bytes_read: *mut u32,
            lp_total_bytes_avail: *mut u32,
            lp_bytes_left_this_message: *mut u32,
        ) -> i32;
    }

    #[repr(C)]
    struct FdSet {
        fd_count: u32,
        fd_array: [usize; 64],
    }

    #[repr(C)]
    struct Timeval {
        tv_sec: i32,
        tv_usec: i32,
    }

    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn select(
            nfds: i32,
            readfds: *mut FdSet,
            writefds: *mut FdSet,
            exceptfds: *mut FdSet,
            timeout: *const Timeval,
        ) -> i32;
    }

    pub fn lock_file_sentinel(file: &File, blocking: bool) -> io::Result<()> {
        let mut overlapped = Overlapped::sentinel();
        let flags = if blocking {
            LOCKFILE_EXCLUSIVE_LOCK
        } else {
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY
        };
        // SAFETY: `file` owns a live Win32 file handle and `overlapped` is valid for the call.
        let ok = unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &mut overlapped) };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION) {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, err));
            }
            return Err(err);
        }
        Ok(())
    }

    pub fn unlock_file_sentinel(file: &File) -> io::Result<()> {
        let mut overlapped = Overlapped::sentinel();
        // SAFETY: `file` owns a live Win32 file handle; 5-arg `UnlockFileEx` with `dwReserved = 0`.
        let ok = unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut overlapped) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub struct Win32JobObject {
        handle: RawHandle,
    }

    // SAFETY: Win32 Job Object kernel handles are process-wide and safe to transfer across threads.
    unsafe impl Send for Win32JobObject {}

    impl Win32JobObject {
        pub fn new_kill_on_close() -> io::Result<Self> {
            // SAFETY: null security attributes and unnamed job object are valid Win32 arguments.
            let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic_limit_information.limit_flags = JOB_OBJECT_CONTAINMENT_FLAGS;
            // SAFETY: `info` has exact Win32 ABI size (compile-time asserted).
            let ok = unsafe {
                SetInformationJobObject(
                    handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&info as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                )
            };
            if ok == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    CloseHandle(handle);
                }
                return Err(err);
            }
            Ok(Self { handle })
        }

        pub fn assign_child(&self, child: &Child) -> io::Result<()> {
            // SAFETY: both `self.handle` and `child.as_raw_handle()` are valid live handles.
            let ok = unsafe { AssignProcessToJobObject(self.handle, child.as_raw_handle()) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub fn terminate(&self, exit_code: u32) {
            // SAFETY: `self.handle` is a valid live Job Object handle.
            unsafe {
                let _ = TerminateJobObject(self.handle, exit_code);
            }
        }
    }

    impl Drop for Win32JobObject {
        fn drop(&mut self) {
            // SAFETY: handle is owned uniquely by `Self` and closed once on drop.
            unsafe {
                let _ = TerminateJobObject(self.handle, 1);
                let _ = CloseHandle(self.handle);
            }
        }
    }

    pub fn peek_pipe_available(handle: RawHandle) -> io::Result<u32> {
        let mut avail: u32 = 0;
        // SAFETY: `handle` is a valid pipe handle and `avail` is writable.
        let ok = unsafe {
            PeekNamedPipe(
                handle,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut avail,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(avail)
    }

    pub fn wait_socket_ready(
        raw_socket: usize,
        write: bool,
        timeout: Duration,
    ) -> io::Result<bool> {
        let mut set = FdSet {
            fd_count: 1,
            fd_array: [0; 64],
        };
        set.fd_array[0] = raw_socket;
        let tv = Timeval {
            tv_sec: timeout.as_secs().min(i32::MAX as u64) as i32,
            tv_usec: timeout.subsec_micros() as i32,
        };
        let (rfds, wfds) = if write {
            (std::ptr::null_mut(), &mut set as *mut FdSet)
        } else {
            (&mut set as *mut FdSet, std::ptr::null_mut())
        };
        // SAFETY: `set` and `tv` are valid stack structs for the duration of `select`.
        let rc = unsafe { select(0, rfds, wfds, std::ptr::null_mut(), &tv) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(rc > 0)
    }

    /// Run a supervised command inside a Win32 Job Object with non-blocking
    /// `PeekNamedPipe` stdout/stderr draining, timeout, and cancellation.
    #[allow(clippy::too_many_arguments)]
    pub fn run_supervised_windows_pipes(
        command: &str,
        cwd: &Path,
        timeout_ms: Option<u64>,
        output_cap: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Option<i32>, Vec<u8>, Vec<u8>, bool, bool, bool, bool, bool), io::Error> {
        run_supervised_windows_pipes_with_progress(
            command, cwd, timeout_ms, output_cap, cancelled, None,
        )
    }

    /// Run a supervised command inside a Win32 Job Object with full multi-chunk
    /// `PeekNamedPipe` draining (no 16 KiB post-exit drop) and optional live
    /// `(is_stderr, chunk)` streaming progress callback.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn run_supervised_windows_pipes_with_progress(
        command: &str,
        cwd: &Path,
        timeout_ms: Option<u64>,
        output_cap: usize,
        cancelled: &dyn Fn() -> bool,
        mut on_chunk: Option<&mut dyn FnMut(bool, &[u8])>,
    ) -> Result<(Option<i32>, Vec<u8>, Vec<u8>, bool, bool, bool, bool, bool), io::Error> {
        use std::os::windows::process::CommandExt;

        let preferred = std::env::var("ZENPI_WINDOWS_SHELL").ok();
        let comspec = std::env::var("ComSpec").ok();
        let pwsh = discover_pwsh();
        let git_bash = discover_git_bash();
        let inv = resolve_windows_shell(
            command,
            preferred.as_deref(),
            comspec.as_deref(),
            pwsh.as_deref(),
            git_bash.as_deref(),
        );
        let job = Win32JobObject::new_kill_on_close()?;
        let mut child = Command::new(&inv.program)
            .args(&inv.args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let _ = job.assign_child(&child);

        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let mut stdout_buf = Vec::<u8>::new();
        let mut stderr_buf = Vec::<u8>::new();
        let mut stdout_trunc = false;
        let mut stderr_trunc = false;
        let started = Instant::now();
        let mut timed_out = false;
        let mut was_cancelled = false;
        let mut tree_terminated = false;
        let mut exit_code: Option<i32> = None;

        fn drain_reader<R: Read + AsRawHandle>(
            pipe_opt: &mut Option<R>,
            dst: &mut Vec<u8>,
            trunc: &mut bool,
            output_cap: usize,
            is_stderr: bool,
            on_chunk: &mut Option<&mut dyn FnMut(bool, &[u8])>,
        ) -> bool {
            let mut drained_any = false;
            let mut close_pipe = false;
            if let Some(pipe) = pipe_opt.as_mut() {
                let mut tmp = [0u8; 16 * 1024];
                loop {
                    match peek_pipe_available(pipe.as_raw_handle()) {
                        Ok(0) => break,
                        Ok(avail) => {
                            let to_read = (avail as usize).min(tmp.len());
                            match pipe.read(&mut tmp[..to_read]) {
                                Ok(0) => {
                                    close_pipe = true;
                                    break;
                                }
                                Ok(n) => {
                                    drained_any = true;
                                    let chunk = &tmp[..n];
                                    if let Some(cb) = on_chunk.as_deref_mut() {
                                        cb(is_stderr, chunk);
                                    }
                                    let rem = output_cap.saturating_sub(dst.len());
                                    if n <= rem {
                                        dst.extend_from_slice(chunk);
                                    } else {
                                        dst.extend_from_slice(&chunk[..rem]);
                                        *trunc = true;
                                    }
                                }
                                Err(_) => {
                                    close_pipe = true;
                                    break;
                                }
                            }
                        }
                        Err(_) => {
                            close_pipe = true;
                            break;
                        }
                    }
                }
            }
            if close_pipe {
                *pipe_opt = None;
            }
            drained_any
        }

        loop {
            drain_reader(
                &mut stdout_pipe,
                &mut stdout_buf,
                &mut stdout_trunc,
                output_cap,
                false,
                &mut on_chunk,
            );
            drain_reader(
                &mut stderr_pipe,
                &mut stderr_buf,
                &mut stderr_trunc,
                output_cap,
                true,
                &mut on_chunk,
            );

            if let Some(status) = child.try_wait()? {
                exit_code = status.code();
                // Drain all residual buffered pipe data (even > 16 KiB) until EOF/empty.
                let drain_deadline = Instant::now() + Duration::from_millis(250);
                while stdout_pipe.is_some() || stderr_pipe.is_some() {
                    let a = drain_reader(
                        &mut stdout_pipe,
                        &mut stdout_buf,
                        &mut stdout_trunc,
                        output_cap,
                        false,
                        &mut on_chunk,
                    );
                    let b = drain_reader(
                        &mut stderr_pipe,
                        &mut stderr_buf,
                        &mut stderr_trunc,
                        output_cap,
                        true,
                        &mut on_chunk,
                    );
                    if !a && !b {
                        break;
                    }
                    if Instant::now() >= drain_deadline {
                        break;
                    }
                }
                break;
            }
            if cancelled() {
                was_cancelled = true;
                job.terminate(1);
                tree_terminated = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            if let Some(limit_ms) = timeout_ms
                && started.elapsed() >= Duration::from_millis(limit_ms)
            {
                timed_out = true;
                job.terminate(1);
                tree_terminated = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok((
            exit_code,
            stdout_buf,
            stderr_buf,
            stdout_trunc,
            stderr_trunc,
            timed_out,
            was_cancelled,
            tree_terminated,
        ))
    }

    /// Windows cancellable JSON-RPC frame exchange for executable extensions
    /// backed by a Win32 Job Object and `PeekNamedPipe`.
    pub fn exchange_extension_frame_windows(
        command: &mut Command,
        encoded: &[u8],
        limit: usize,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, String> {
        let job = Win32JobObject::new_kill_on_close().map_err(|e| e.to_string())?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn extension: {e}"))?;
        let _ = job.assign_child(&child);
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(encoded)
                .and_then(|_| stdin.flush())
                .map_err(|e| format!("write extension request: {e}"))?;
        }
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| "extension stdout pipe unavailable".to_owned())?;
        let started = Instant::now();
        let mut response = Vec::new();
        loop {
            if cancelled() {
                job.terminate(1);
                let _ = child.kill();
                let _ = child.wait();
                return Err("extension call cancelled".into());
            }
            if started.elapsed() >= timeout {
                job.terminate(1);
                let _ = child.kill();
                let _ = child.wait();
                return Err("extension call timed out".into());
            }
            if let Ok(avail) = peek_pipe_available(stdout.as_raw_handle())
                && avail > 0
            {
                let mut tmp = [0u8; 4096];
                let to_read = (avail as usize).min(tmp.len());
                match stdout.read(&mut tmp[..to_read]) {
                    Ok(0) => break,
                    Ok(n) => {
                        response.extend_from_slice(&tmp[..n]);
                        if response.len() > limit {
                            job.terminate(1);
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err("extension reply exceeded byte limit".into());
                        }
                        if response.contains(&b'\n') {
                            break;
                        }
                    }
                    Err(e) => return Err(format!("read extension reply: {e}")),
                }
            } else if child.try_wait().map_err(|e| e.to_string())?.is_some() {
                break;
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        job.terminate(0);
        let _ = child.wait();
        Ok(response)
    }
}

#[cfg(windows)]
pub use imp::{
    Win32JobObject, exchange_extension_frame_windows, lock_file_sentinel, peek_pipe_available,
    run_supervised_windows_pipes, run_supervised_windows_pipes_with_progress, unlock_file_sentinel,
    wait_socket_ready,
};
