//! Non-Shrinking WORM Lineage GC (`0` `ftruncate`!) and `.slab` `HAS_BLOBS`
//! reference scanning for `MediaBlobStore::gc`.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;

use crate::protocols::blob_store::validate_sha256_hex;

use super::abi::{
    EXTENT_FLAG_READONLY, SLAB_HEADER_LEN, SlabHeaderV1, TURN_FRAME_HEADER_LEN, TurnFrameHeaderV1,
    format_uuid_hex, parse_uuid_hex,
};
use super::extent::{
    BRANCH_MANIFEST_FILE, DEPS_DIR_NAME, HEAD_SLAB_FILE, SlabError, TurnFrameView,
    create_slab_file, generate_uuid_16, now_unix_ms, read_manifest, write_manifest_atomic,
};
use super::spine::pwrite_all;
use super::vm::{MmapSegment, page_align_log2};

/// Receipt for [`compact_extent_for_gc`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcCompactReport {
    pub old_uuid: [u8; 16],
    pub new_uuid: [u8; 16],
    pub copied_bytes: u32,
    pub reclaimed_old_file_bytes: u64,
}

/// Receipt for [`gc_unreferenced_deps`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlabGcReport {
    pub scanned_deps: usize,
    pub unlinked_deps: usize,
    pub reclaimed_bytes: u64,
}

/// Non-Shrinking WORM GC compaction:
/// Copy `[64..max_cutoff)` from an existing parent extent into a brand-new UUID
/// `.slab` inode, atomically swap `branch.manifest`, and `unlink(old)` — NEVER
/// calling `ftruncate` on any published `.slab` inode so concurrent readers with
/// the old unlinked inode mapped stay `0-SIGBUS`!
pub fn compact_extent_for_gc(
    session_dir: &Path,
    old_uuid: [u8; 16],
    max_cutoff_bytes: u32,
) -> Result<GcCompactReport, SlabError> {
    let mut manifest = read_manifest(session_dir)?;
    let count = manifest.extent_count as usize;
    let slot_idx = manifest.extents[..count]
        .iter()
        .position(|d| d.slab_uuid == old_uuid && !d.is_head())
        .ok_or_else(|| SlabError::InvalidState("extent UUID not found in parent deps".into()))?;

    let deps_dir = session_dir.join(DEPS_DIR_NAME);
    let old_path = deps_dir.join(format!("{}.slab", format_uuid_hex(&old_uuid)));
    let old_meta = fs::symlink_metadata(&old_path)?;
    let old_file_bytes = old_meta.len();

    let copy_end = (max_cutoff_bytes as usize)
        .max(SLAB_HEADER_LEN)
        .min(old_file_bytes as usize);
    let old_seg = MmapSegment::map_readonly(&old_path, Some(copy_end))?;
    let old_hdr = SlabHeaderV1::decode(&old_seg.as_bytes()[..SLAB_HEADER_LEN])?;

    let new_uuid = generate_uuid_16();
    let new_hdr = SlabHeaderV1::new(
        page_align_log2(),
        new_uuid,
        old_hdr.parent_slab_uuid,
        now_unix_ms(),
        old_hdr.parent_cutoff_bytes,
    );
    let new_path = deps_dir.join(format!("{}.slab", format_uuid_hex(&new_uuid)));
    let new_file = create_slab_file(&new_path, &new_hdr)?;
    if copy_end > SLAB_HEADER_LEN {
        pwrite_all(
            &new_file,
            SLAB_HEADER_LEN as u64,
            &old_seg.as_bytes()[SLAB_HEADER_LEN..copy_end],
        )?;
    }
    new_file.sync_data()?;
    drop(new_file);
    drop(old_seg);

    // Atomic manifest swap pointing `slot_idx` at `new_uuid`.
    manifest.extents[slot_idx].slab_uuid = new_uuid;
    manifest.extents[slot_idx].cutoff_bytes = copy_end as u32;
    manifest.extents[slot_idx].flags = EXTENT_FLAG_READONLY;
    write_manifest_atomic(session_dir, &manifest)?;

    // Unlink old inode safely (existing mmap readers keep the inode alive until munmap).
    let _ = fs::remove_file(&old_path);

    Ok(GcCompactReport {
        old_uuid,
        new_uuid,
        copied_bytes: copy_end as u32,
        reclaimed_old_file_bytes: old_file_bytes,
    })
}

/// Remove any `deps/*.slab` files inside `session_dir` no longer referenced by
/// `branch.manifest` via `unlink()` (never `ftruncate`).
pub fn gc_unreferenced_deps(session_dir: &Path) -> Result<SlabGcReport, SlabError> {
    let manifest = read_manifest(session_dir)?;
    let live_uuids: BTreeSet<[u8; 16]> = manifest
        .active_extents()
        .iter()
        .map(|d| d.slab_uuid)
        .collect();
    let deps_dir = session_dir.join(DEPS_DIR_NAME);
    let mut report = SlabGcReport::default();
    if !deps_dir.is_dir() {
        return Ok(report);
    }
    for entry in fs::read_dir(&deps_dir)? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(hex) = name.strip_suffix(".slab") else {
            continue;
        };
        let Some(uuid) = parse_uuid_hex(hex) else {
            continue;
        };
        report.scanned_deps += 1;
        if !live_uuids.contains(&uuid) {
            let size = meta.len();
            if fs::remove_file(&path).is_ok() {
                report.unlinked_deps += 1;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(size);
            }
        }
    }
    Ok(report)
}

/// Scan a single `.slab` file via `PROT_READ` mmap (immediate `close(fd)`) and
/// collect every SHA-256 blob digest referenced by frames with `FLAG_HAS_BLOBS`
/// or `blob_ref_count > 0` (`O(1)` per frame without parsing JSON!).
pub fn scan_slab_file_blob_refs(slab_path: &Path, out: &mut BTreeSet<String>) -> io::Result<usize> {
    let seg = MmapSegment::map_readonly(slab_path, Some(SLAB_HEADER_LEN))?;
    let bytes = seg.as_bytes();
    if SlabHeaderV1::decode(&bytes[..SLAB_HEADER_LEN]).is_err() {
        return Ok(0);
    }
    let mut added = 0_usize;
    let mut off = SLAB_HEADER_LEN;
    while off + TURN_FRAME_HEADER_LEN <= bytes.len() {
        let Ok(hdr) = TurnFrameHeaderV1::decode(&bytes[off..off + TURN_FRAME_HEADER_LEN]) else {
            break;
        };
        let step = hdr.total_padded_bytes as usize;
        if off + step > bytes.len() {
            break;
        }
        if hdr.has_blobs()
            && let Ok(view) = TurnFrameView::parse_and_verify(&bytes[off..off + step])
        {
            for sha in view.blob_refs() {
                if validate_sha256_hex(sha).is_ok() && out.insert(sha.to_owned()) {
                    added += 1;
                }
            }
        }
        off += step;
    }
    Ok(added)
}

/// Recursively scan a directory tree (either a single slab session dir or a
/// sessions root containing many slab session dirs) for `HAS_BLOBS` references.
pub fn collect_slab_blob_refs(root: &Path) -> io::Result<BTreeSet<String>> {
    let mut refs = BTreeSet::new();
    collect_slab_blob_refs_into(root, &mut refs, 0)?;
    Ok(refs)
}

fn collect_slab_blob_refs_into(
    dir: &Path,
    out: &mut BTreeSet<String>,
    depth: usize,
) -> io::Result<()> {
    if depth > 4 || !dir.exists() {
        return Ok(());
    }
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_file() {
        if dir.extension().and_then(|e| e.to_str()) == Some("slab") {
            let _ = scan_slab_file_blob_refs(dir, out);
        }
        return Ok(());
    }
    if !meta.is_dir() {
        return Ok(());
    }
    // Fast path if `dir` is a slab session directory.
    if dir.join(BRANCH_MANIFEST_FILE).is_file() {
        let head = dir.join(HEAD_SLAB_FILE);
        if head.is_file() {
            let _ = scan_slab_file_blob_refs(&head, out);
        }
        let deps = dir.join(DEPS_DIR_NAME);
        if deps.is_dir() {
            for entry in fs::read_dir(&deps)? {
                let path = entry?.path();
                if path.extension().and_then(|e| e.to_str()) == Some("slab") {
                    let _ = scan_slab_file_blob_refs(&path, out);
                }
            }
        }
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        collect_slab_blob_refs_into(&path, out, depth + 1)?;
    }
    Ok(())
}
