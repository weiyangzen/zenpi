//! Atomic, symlink-refusing, compare-and-replace owner checkpoint I/O.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::MAX_PROJECT_WORKSPACE_BYTES;

/// Refuse links and oversized input before parsing or allocating its contents.
pub(crate) fn read_owner_checkpoint(path: &Path) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    // Validate the opened object, not a pathname that can change before open.
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_PROJECT_WORKSPACE_BYTES as u64 {
        return Err("invalid or oversized project owner checkpoint".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_PROJECT_WORKSPACE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_PROJECT_WORKSPACE_BYTES {
        return Err("project checkpoint exceeds byte limit".into());
    }
    Ok(Some(bytes))
}
/// Remote receipts, acknowledgements and intents live beside the project
/// checkpoint, never inside it (ZE-510): a build without the remote feature
/// reads `project-workspace.json` alone and never sees remote state.
pub(crate) const REMOTE_STATE_FILE: &str = "remote-state.json";

pub(super) fn core_checkpoint(
    workspace: &impl Serialize,
    sessions: &std::collections::BTreeMap<String, PathBuf>,
    revision: u64,
    subtabs: &std::collections::BTreeMap<String, crate::worktree::subtab::SubtabState>,
) -> Result<Vec<u8>, String> {
    serde_json::to_vec(
        &serde_json::json!({"schema_version":1, "workspace":workspace,
        "sessions":sessions, "workspace_revision":revision, "subtabs":subtabs}),
    )
    .map_err(|e| e.to_string())
}

/// Compare-and-replace baselines of the two owner checkpoint files.
#[derive(Debug, Clone)]
pub(super) struct OwnerCheckpoint {
    pub(super) path: PathBuf,
    pub(super) previous: Option<Vec<u8>>,
    pub(super) remote_previous: Option<Vec<u8>>,
}

impl OwnerCheckpoint {
    /// Replace the core checkpoint and, when given, the remote state, under
    /// one lock; an unchanged file is only checked. Core lands first: a crash between the two renames leaves a remote
    /// reservation unresolved, an unknown outcome, never a remote result the
    /// workspace does not show.
    pub(super) fn commit(&mut self, core: &[u8], remote: Option<&[u8]>) -> Result<(), String> {
        let remote_path = self.path.with_file_name(REMOTE_STATE_FILE);
        let mut writes = vec![(self.path.as_path(), self.previous.as_deref(), core)];
        if let Some(bytes) = remote {
            writes.push((
                remote_path.as_path(),
                self.remote_previous.as_deref(),
                bytes,
            ));
        }
        write_owner_files(&writes)?;
        self.previous = Some(core.to_vec());
        if let Some(bytes) = remote {
            self.remote_previous = Some(bytes.to_vec());
        }
        Ok(())
    }
}

/// Each write is `(path, expected current bytes, replacement)`; a replacement
/// equal to the current bytes is only checked. The first path's lock guards them all,
/// every file is checked before any is staged, and every replacement is
/// durable before the first rename.
type OwnerFileWrite<'a> = (&'a Path, Option<&'a [u8]>, &'a [u8]);
fn write_owner_files(writes: &[OwnerFileWrite<'_>]) -> Result<(), String> {
    use std::io::Write;
    let (first, _, _) = writes.first().ok_or("no project checkpoint to write")?;
    if writes
        .iter()
        .any(|(_, _, bytes)| bytes.len() > MAX_PROJECT_WORKSPACE_BYTES)
    {
        return Err("project checkpoint exceeds byte limit".into());
    }
    let lock_path = first.with_extension("lock");
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let lock = options.open(&lock_path).map_err(|e| e.to_string())?;
    if !lock
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("invalid project checkpoint lock".into());
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("project checkpoint is being updated".into());
        }
    }
    struct Unlock(std::fs::File);
    impl Drop for Unlock {
        fn drop(&mut self) {
            #[cfg(unix)]
            {
                use std::os::fd::AsRawFd;
                unsafe {
                    libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
                }
            }
        }
    }
    let _guard = Unlock(lock);
    for (path, previous, _) in writes {
        if read_owner_checkpoint(path)?.as_deref() != *previous {
            return Err(
                "project checkpoint changed in another host; reopen the host before modifying projects"
                    .into(),
            );
        }
    }
    let mut staged = Vec::new();
    let result = (|| -> std::io::Result<()> {
        for (path, previous, bytes) in writes {
            if Some(*bytes) == *previous {
                continue;
            }
            let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            staged.push((temporary, *path));
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        for (temporary, path) in &staged {
            std::fs::rename(temporary, path)?;
        }
        staged.clear();
        std::fs::File::open(
            first
                .parent()
                .ok_or_else(|| std::io::Error::other("missing checkpoint parent"))?,
        )?
        .sync_all()?;
        Ok(())
    })();
    for (temporary, _) in staged {
        let _ = std::fs::remove_file(temporary);
    }
    result.map_err(|e| e.to_string())
}

#[cfg(test)]
pub(super) fn write_owner_checkpoint(
    path: &Path,
    previous: Option<&[u8]>,
    bytes: &[u8],
) -> Result<(), String> {
    write_owner_files(&[(path, previous, bytes)])
}
