//! Lazy `~/.zenpi/catalog.roslab` (`0600`, `O_NOFOLLOW`, `PROT_READ | MAP_SHARED`).
//!
//! Static built-in `ModelRegistry` and prompt literals remain in binary `.rodata`
//! (`0` idle `VmRSS` regression on `G-LOAD(2000)` `<= 5.50 MiB`); this module only
//! maps dynamic user `config.toml` profiles, `skills/` metadata index, and
//! pre-extracted provider SPKI SHA-256 pins on first demand.
#![forbid(unsafe_code)]

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use crate::config::{ConfigFile, ConfigPaths};
use crate::synergy::roslab_abi::{
    CatalogRoslabView, ROSLAB_HEADER_LEN, RoslabAbiError, SpkiPinEntryV1, encode_catalog_roslab,
};

use super::extent::{ensure_private_dir, now_unix_ms};
use super::vm::{MmapSegment, trim_allocator_heaps};

/// Default catalog roslab filename under `~/.zenpi/`.
pub const CATALOG_ROSLAB_FILE: &str = "catalog.roslab";

/// Mapped `PROT_READ | MAP_SHARED` handle to `~/.zenpi/catalog.roslab` (`0` held FDs).
#[derive(Debug, Clone)]
pub struct MappedCatalogRoslab {
    path: PathBuf,
    segment: Arc<MmapSegment>,
}

impl MappedCatalogRoslab {
    /// Open and verify an existing `0600` `catalog.roslab` file (`O_NOFOLLOW`,
    /// `S_IFREG`, `PROT_READ | MAP_SHARED`, immediate `close(fd)`).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, RoslabError> {
        let path = path.as_ref();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::symlink_metadata(path)?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(RoslabError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "catalog.roslab must be a regular non-symlink file",
                )));
            }
            if meta.mode() & 0o077 != 0 {
                return Err(RoslabError::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "catalog.roslab must have 0600 permissions",
                )));
            }
        }
        let segment = MmapSegment::map_readonly(path, Some(ROSLAB_HEADER_LEN))?;
        let _ = CatalogRoslabView::parse_and_verify(segment.as_bytes())?;
        Ok(Self {
            path: path.to_path_buf(),
            segment,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn byte_len(&self) -> usize {
        self.segment.len()
    }

    pub fn view(&self) -> Result<CatalogRoslabView<'_>, RoslabAbiError> {
        CatalogRoslabView::parse_and_verify(self.segment.as_bytes())
    }

    pub fn advise_cold(&self) {
        self.segment.advise_cold();
    }
}

/// Lazy handle that maps `~/.zenpi/catalog.roslab` strictly on first lookup so
/// idle headless agents incur `0` extra `VmRSS` pages at startup (`G-LOAD(2000)`).
#[derive(Debug)]
pub struct LazyCatalogRoslab {
    path: PathBuf,
    mapped: OnceLock<Option<MappedCatalogRoslab>>,
}

impl LazyCatalogRoslab {
    pub fn for_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            mapped: OnceLock::new(),
        }
    }

    pub fn for_config_paths(paths: &ConfigPaths) -> Self {
        Self::for_path(paths.root.join(CATALOG_ROSLAB_FILE))
    }

    pub fn is_mapped(&self) -> bool {
        self.mapped.get().is_some()
    }

    pub fn get(&self) -> Option<&MappedCatalogRoslab> {
        self.mapped
            .get_or_init(|| MappedCatalogRoslab::open(&self.path).ok())
            .as_ref()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RoslabError {
    #[error("catalog roslab ABI error: {0}")]
    Abi(#[from] RoslabAbiError),
    #[error("catalog roslab I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("catalog roslab JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Atomically build and publish `0600` `~/.zenpi/catalog.roslab` containing ONLY
/// dynamic user `config.toml` profiles (zero secrets!), dynamic `skills/` index,
/// and pre-extracted provider SPKI SHA-256 pins.
pub fn write_catalog_roslab(
    dest_path: &Path,
    config: &ConfigFile,
    skills_dir: Option<&Path>,
    spki_pins: &[SpkiPinEntryV1],
) -> Result<MappedCatalogRoslab, RoslabError> {
    if let Some(parent) = dest_path.parent() {
        ensure_private_dir(parent)?;
    }
    let profiles_json = serde_json::to_vec(&config.profiles)?;
    let skills_index = scan_skills_index(skills_dir)?;
    let skills_json = serde_json::to_vec(&skills_index)?;
    let image = encode_catalog_roslab(now_unix_ms(), &profiles_json, &skills_json, spki_pins)?;

    let tmp = dest_path.with_extension(format!("roslab.{}.tmp", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let mut file = opts.open(&tmp)?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(&image)?;
        file.flush()?;
        file.sync_data()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    fs::rename(&tmp, dest_path)?;
    MappedCatalogRoslab::open(dest_path)
}

/// Release idle allocator arenas after a turn or compaction (`ZPP-017`).
pub fn post_turn_memory_trim() {
    trim_allocator_heaps();
}

/// Scan a user `skills/` directory into a compact deterministic name->relative-path index.
fn scan_skills_index(skills_dir: Option<&Path>) -> io::Result<Vec<(String, String)>> {
    let Some(dir) = skills_dir else {
        return Ok(Vec::new());
    };
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if meta.is_dir() && path.join("SKILL.md").is_file() {
            out.push((name.to_owned(), format!("{name}/SKILL.md")));
        } else if meta.is_file() && name.ends_with(".md") {
            out.push((name.trim_end_matches(".md").to_owned(), name.to_owned()));
        }
    }
    out.sort();
    Ok(out)
}
