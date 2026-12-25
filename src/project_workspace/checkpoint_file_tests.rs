#![cfg(all(test, unix))]

use super::MAX_PROJECT_WORKSPACE_BYTES;
use super::checkpoint::{read_owner_checkpoint, write_owner_checkpoint};
use std::os::unix::fs::{FileTypeExt, symlink};
use std::path::{Path, PathBuf};

fn fifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
}

#[test]
fn checkpoint_descriptor_refuses_nonfiles_and_oversized_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let checkpoint = temp.path().join("checkpoint.json");
    assert_eq!(read_owner_checkpoint(&checkpoint).unwrap(), None);
    std::fs::write(&checkpoint, b"original").unwrap();
    assert_eq!(
        read_owner_checkpoint(&checkpoint).unwrap(),
        Some(b"original".to_vec())
    );
    let link = temp.path().join("link.json");
    symlink(&checkpoint, &link).unwrap();
    let directory = temp.path().join("directory");
    std::fs::create_dir(&directory).unwrap();
    for candidate in [&link, &directory] {
        assert!(read_owner_checkpoint(candidate).is_err());
    }
    let huge = temp.path().join("oversized.json");
    std::fs::File::create(&huge)
        .unwrap()
        .set_len(MAX_PROJECT_WORKSPACE_BYTES as u64 + 1)
        .unwrap();
    assert!(read_owner_checkpoint(&huge).is_err());
    assert_eq!(std::fs::read(&checkpoint).unwrap(), b"original");
}

#[test]
fn checkpoint_lock_refuses_nonfiles_without_publication() {
    let temp = tempfile::tempdir().unwrap();
    let checkpoint = temp.path().join("checkpoint.json");
    std::fs::write(&checkpoint, b"original").unwrap();
    let lock = checkpoint.with_extension("lock");
    for kind in ["directory", "symlink"] {
        match kind {
            "directory" => std::fs::create_dir(&lock).unwrap(),
            _ => symlink(&checkpoint, &lock).unwrap(),
        }
        assert!(write_owner_checkpoint(&checkpoint, Some(b"original"), b"next").is_err());
        assert_eq!(std::fs::read(&checkpoint).unwrap(), b"original");
        assert!(
            !checkpoint
                .with_extension(format!("{}.tmp", std::process::id()))
                .exists()
        );
        if kind == "directory" {
            std::fs::remove_dir(&lock).unwrap();
        } else {
            std::fs::remove_file(&lock).unwrap();
        }
    }
    write_owner_checkpoint(&checkpoint, Some(b"original"), b"next").unwrap();
    assert_eq!(
        read_owner_checkpoint(&checkpoint).unwrap(),
        Some(b"next".to_vec())
    );
    assert!(write_owner_checkpoint(&checkpoint, Some(b"original"), b"stale").is_err());
    assert_eq!(std::fs::read(&checkpoint).unwrap(), b"next");
}

#[test]
fn checkpoint_fifo_refusal_is_bounded_in_a_child_process() {
    const CHILD: &str = "ZENPI_CHECKPOINT_FIFO_CHILD";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = PathBuf::from(root);
        assert!(read_owner_checkpoint(&root.join("read-fifo")).is_err());
        assert!(
            write_owner_checkpoint(&root.join("checkpoint.json"), Some(b"original"), b"next")
                .is_err()
        );
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    fifo(&temp.path().join("read-fifo"));
    fifo(&temp.path().join("checkpoint.lock"));
    std::fs::write(temp.path().join("checkpoint.json"), b"original").unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "project_workspace::checkpoint_file_tests::checkpoint_fifo_refusal_is_bounded_in_a_child_process"])
        .env(CHILD, temp.path()).spawn().unwrap();
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if started.elapsed() >= std::time::Duration::from_secs(3) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("checkpoint FIFO refusal blocked");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        std::fs::read(temp.path().join("checkpoint.json")).unwrap(),
        b"original"
    );
    for name in ["read-fifo", "checkpoint.lock"] {
        assert!(
            std::fs::symlink_metadata(temp.path().join(name))
                .unwrap()
                .file_type()
                .is_fifo()
        );
    }
}
