//! Single-writer Non-Shrinking WORM `LineageExtent` engine, zero-copy
//! `TurnFrameView<'_>`, `LineageSnapshot`, hard-link `deps/` fork (+ `EXDEV`
//! fallback), and `MAX_EXTENT_CHAIN = 8` tiny-tail coalescing.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use serde_json::{Map, Value};
use thiserror::Error;

use crate::core::{Turn, TurnRole};
use crate::protocols::blob_store::validate_sha256_hex;

use super::abi::{
    ATOM_FLAG_CACHE_ELIGIBLE, ATOM_FLAG_OPAQUE_STATE, ATOM_FLAG_PRE_ESCAPED, AbiError,
    BLOB_REF_STRIDE, BRANCH_MANIFEST_LEN, BranchManifestV1, CONTENT_ATOM_LEN, ContentAtomKind,
    ContentAtomV1, EXTENT_FLAG_HEAD, EXTENT_FLAG_READONLY, ExtentDescriptorV1,
    FLAG_ENCRYPTED_REASONING, FLAG_HAS_BLOBS, FLAG_PRE_ESCAPED_ATOMS, FRAME_MAGIC,
    MAX_EXTENT_CHAIN, RecordKind, RelSpan32, SLAB_HEADER_LEN, SlabHeaderV1, SpineEntryV1,
    SpineHeaderV1, TURN_FRAME_HEADER_LEN, TurnFrameHeaderV1, align_up_64, crc32c, encode_turn_role,
    format_uuid_hex,
};
use super::spine::{
    SpineIndex, create_spine_file, open_spine_rw, pwrite_all, read_spine_file_bytes,
    recover_spine_bytes, session_id_hash128, write_spine_entry, write_spine_header,
};
use super::vm::{MmapSegment, page_align_log2, preallocate_append};

/// Tiny-tail coalescing threshold (`256 KiB`): only tiny tail deltas below this
/// size are coalesced on depth-8 fork chains; heavy `>= 256 KiB` root prefixes
/// stay untouched via `fs::hard_link`.
pub const TINY_TAIL_COALESCE_BYTES: u32 = 256 * 1024;
/// Canonical manifest filename inside a slab session directory.
pub const BRANCH_MANIFEST_FILE: &str = "branch.manifest";
/// Canonical spine index filename inside a slab session directory.
pub const SESSION_SPINE_FILE: &str = "session.spine";
/// Canonical writable head extent filename inside a slab session directory.
pub const HEAD_SLAB_FILE: &str = "head.slab";
/// Canonical subdirectory storing hard-linked immutable parent extents.
pub const DEPS_DIR_NAME: &str = "deps";

#[derive(Debug, Error)]
pub enum SlabError {
    #[error("slab ABI error: {0}")]
    Abi(#[from] AbiError),
    #[error("slab I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("slab JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid UTF-8 in slab frame: {0}")]
    Utf8(#[from] std::str::Utf8Error),
    #[error("extent {ext_id} out of range (count={extent_count})")]
    MissingExtent { ext_id: u8, extent_count: usize },
    #[error("frame slice [{off}..{end}) exceeds extent cutoff {limit}")]
    FrameOutOfBounds { off: u32, end: u32, limit: usize },
    #[error("invalid slab state: {0}")]
    InvalidState(String),
}

/// Strategy controlling how parent extents are materialized into `deps/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkMode {
    /// Try `fs::hard_link` first; fall back to bounded range-copy on `EXDEV`
    /// (cross-device link error).
    HardLinkWithExdevFallback,
    /// Force the `EXDEV` range-copy fallback path (for deterministic testing).
    ForceRangeCopy,
}

/// Zero-copy borrowed view of one validated `TurnFrame` inside a `PROT_READ` slab.
#[derive(Debug, Clone, Copy)]
pub struct TurnFrameView<'a> {
    pub header: TurnFrameHeaderV1,
    raw: &'a [u8],
}

impl<'a> TurnFrameView<'a> {
    /// Validate header, payload CRC32C, atom bounds/CRCs, and UTF-8 spans in place.
    pub fn parse_and_verify(raw: &'a [u8]) -> Result<Self, SlabError> {
        if raw.len() < TURN_FRAME_HEADER_LEN {
            return Err(AbiError::InvalidLength {
                expected: TURN_FRAME_HEADER_LEN,
                actual: raw.len(),
            }
            .into());
        }
        let header = TurnFrameHeaderV1::decode(&raw[..TURN_FRAME_HEADER_LEN])?;
        if raw.len() < header.total_padded_bytes as usize {
            return Err(AbiError::InvalidLength {
                expected: header.total_padded_bytes as usize,
                actual: raw.len(),
            }
            .into());
        }
        let frame = &raw[..header.total_padded_bytes as usize];
        let payload_end = TURN_FRAME_HEADER_LEN + header.payload_len as usize;
        let actual_payload_crc = crc32c(&frame[TURN_FRAME_HEADER_LEN..payload_end]);
        if actual_payload_crc != header.payload_crc32c {
            return Err(AbiError::ErrCrc {
                expected: header.payload_crc32c,
                actual: actual_payload_crc,
            }
            .into());
        }
        // Validate every ContentAtomV1 span & checksum.
        for idx in 0..header.atom_count as usize {
            let off = TURN_FRAME_HEADER_LEN + idx * CONTENT_ATOM_LEN;
            let atom = ContentAtomV1::decode(&frame[off..off + CONTENT_ATOM_LEN])?;
            let slice = atom.span().slice(frame)?;
            let actual_atom_crc = crc32c(slice);
            if actual_atom_crc != atom.atom_crc32c {
                return Err(AbiError::ErrCrc {
                    expected: atom.atom_crc32c,
                    actual: actual_atom_crc,
                }
                .into());
            }
        }
        // Validate UTF-8 on text spans.
        let _ = std::str::from_utf8(header.turn_id_span.slice(frame)?)?;
        let _ = std::str::from_utf8(header.parent_turn_id_span.slice(frame)?)?;
        let _ = std::str::from_utf8(header.content_utf8_span.slice(frame)?)?;
        let _ = std::str::from_utf8(header.canon_meta_json_span.slice(frame)?)?;

        Ok(Self { header, raw: frame })
    }

    pub fn raw_bytes(&self) -> &'a [u8] {
        self.raw
    }

    pub fn record_kind(&self) -> RecordKind {
        self.header.kind().expect("validated on parse")
    }

    pub fn turn_role(&self) -> TurnRole {
        self.header.turn_role()
    }

    pub fn has_blobs(&self) -> bool {
        self.header.has_blobs()
    }

    pub fn pre_escaped_atoms(&self) -> bool {
        self.header.pre_escaped_atoms()
    }

    pub fn encrypted_reasoning(&self) -> bool {
        self.header.encrypted_reasoning()
    }

    pub fn turn_id(&self) -> &'a str {
        let bytes = self
            .header
            .turn_id_span
            .slice(self.raw)
            .expect("validated span");
        std::str::from_utf8(bytes).expect("validated utf8")
    }

    pub fn parent_turn_id(&self) -> Option<&'a str> {
        if self.header.parent_turn_id_span.is_empty() {
            return None;
        }
        let bytes = self
            .header
            .parent_turn_id_span
            .slice(self.raw)
            .expect("validated span");
        Some(std::str::from_utf8(bytes).expect("validated utf8"))
    }

    pub fn content_utf8(&self) -> &'a str {
        let bytes = self
            .header
            .content_utf8_span
            .slice(self.raw)
            .expect("validated span");
        std::str::from_utf8(bytes).expect("validated utf8")
    }

    pub fn canon_meta_json(&self) -> Option<&'a str> {
        if self.header.canon_meta_json_span.is_empty() {
            return None;
        }
        let bytes = self
            .header
            .canon_meta_json_span
            .slice(self.raw)
            .expect("validated span");
        Some(std::str::from_utf8(bytes).expect("validated utf8"))
    }

    /// Zero-copy iterator over all `(ContentAtomV1, &[u8])` slices inside the frame.
    pub fn atoms(&self) -> impl Iterator<Item = (ContentAtomV1, &'a [u8])> + 'a {
        let raw = self.raw;
        let count = self.header.atom_count as usize;
        (0..count).map(move |idx| {
            let off = TURN_FRAME_HEADER_LEN + idx * CONTENT_ATOM_LEN;
            let atom =
                ContentAtomV1::decode(&raw[off..off + CONTENT_ATOM_LEN]).expect("validated atom");
            let bytes = atom.span().slice(raw).expect("validated atom span");
            (atom, bytes)
        })
    }

    /// Zero-copy iterator over the trailing `blob_ref_count × 64B` ASCII hex SHA-256 table.
    pub fn blob_refs(&self) -> impl Iterator<Item = &'a str> + 'a {
        let count = self.header.blob_ref_count as usize;
        let payload_end = TURN_FRAME_HEADER_LEN + self.header.payload_len as usize;
        let table_bytes = count * BLOB_REF_STRIDE;
        let table_start = payload_end.saturating_sub(table_bytes);
        let raw = self.raw;
        (0..count).filter_map(move |idx| {
            let start = table_start + idx * BLOB_REF_STRIDE;
            let slice = raw.get(start..start + BLOB_REF_STRIDE)?;
            std::str::from_utf8(slice).ok()
        })
    }

    /// Materialize an owned [`Turn`] on demand (only for cold/mutation paths).
    pub fn to_turn(&self, created_at_ms: u64) -> Result<Turn, SlabError> {
        let metadata = match self.canon_meta_json() {
            Some(raw_json) if !raw_json.is_empty() => {
                Some(serde_json::from_str::<Value>(raw_json)?)
            }
            _ => None,
        };
        Ok(Turn {
            id: self.turn_id().to_owned(),
            parent_id: self.parent_turn_id().map(str::to_owned),
            role: self.turn_role(),
            content: self.content_utf8().to_owned(),
            created_at_ms,
            metadata,
        })
    }
}

/// Canonicalize JSON metadata by recursively sorting object keys via `BTreeMap`
/// and stripping volatile per-session keys (`session_id`, `seq`, `ts`) so prefixes
/// remain byte-identical across turns and `/btw` branches.
pub fn canonicalize_metadata_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted = BTreeMap::new();
            for (k, v) in map {
                if matches!(k.as_str(), "session_id" | "seq" | "ts") {
                    continue;
                }
                sorted.insert(k.clone(), canonicalize_metadata_json(v));
            }
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_metadata_json).collect()),
        other => other.clone(),
    }
}

/// Collect all valid 64-char lowercase hex SHA-256 blob references inside a JSON value.
pub fn extract_blob_refs_from_json(value: &Value, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(sha) = map.get("sha256").and_then(Value::as_str)
                && validate_sha256_hex(sha).is_ok()
            {
                out.insert(sha.to_owned());
            }
            if let Some(sha) = map.get("blob_sha256").and_then(Value::as_str)
                && validate_sha256_hex(sha).is_ok()
            {
                out.insert(sha.to_owned());
            }
            for v in map.values() {
                extract_blob_refs_from_json(v, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                extract_blob_refs_from_json(item, out);
            }
        }
        _ => {}
    }
}

/// Build a 64B-aligned `SlabABI v1` frame for any of the 8 [`RecordKind`]s,
/// returning `(frame_bytes, payload_crc32c, flags)`.
#[allow(clippy::too_many_arguments)]
pub fn encode_record_frame(
    record_kind: RecordKind,
    role: TurnRole,
    turn_id: &str,
    parent_turn_id: Option<&str>,
    content_utf8: &str,
    metadata: Option<&Value>,
    extra_blob_refs: &[String],
) -> Result<(Vec<u8>, u32, u8), SlabError> {
    let canon_meta_str = match metadata {
        Some(v) => {
            let canon = canonicalize_metadata_json(v);
            serde_json::to_string(&canon)?
        }
        None => String::new(),
    };

    let mut blob_set = BTreeSet::new();
    if let Some(v) = metadata {
        extract_blob_refs_from_json(v, &mut blob_set);
    }
    for sha in extra_blob_refs {
        if validate_sha256_hex(sha).is_ok() {
            blob_set.insert(sha.clone());
        }
    }
    let blob_refs: Vec<String> = blob_set.into_iter().collect();

    let has_encrypted_reasoning = metadata.is_some_and(|m| {
        m.get("annotations")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|a| a["type"] == "native_history"))
            || m.get("thinking_signature").is_some()
            || m.get("signature").is_some()
    });

    // Build pre-escaped ContentAtomV1 payloads so ZPP-016 can stream them directly
    // from PROT_READ memory without JSON-escaping or mutating extent bytes.
    let mut atom_specs: Vec<(u16, u16, Vec<u8>)> = Vec::new();
    if !content_utf8.is_empty() || record_kind == RecordKind::Turn {
        let escaped_text = serde_json::to_vec(content_utf8)?;
        atom_specs.push((
            ContentAtomKind::TextEscapedJson as u16,
            ATOM_FLAG_PRE_ESCAPED | ATOM_FLAG_CACHE_ELIGIBLE,
            escaped_text,
        ));
    }
    if let Some(meta) = metadata {
        if let Some(calls) = meta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let bytes = serde_json::to_vec(&canonicalize_metadata_json(call))?;
                atom_specs.push((
                    ContentAtomKind::ToolUseJson as u16,
                    ATOM_FLAG_PRE_ESCAPED,
                    bytes,
                ));
            }
        }
        if has_encrypted_reasoning && let Some(ann) = meta.get("annotations") {
            let bytes = serde_json::to_vec(&canonicalize_metadata_json(ann))?;
            atom_specs.push((
                ContentAtomKind::ThinkingJson as u16,
                ATOM_FLAG_PRE_ESCAPED | ATOM_FLAG_OPAQUE_STATE,
                bytes,
            ));
        }
    }

    let atom_count = atom_specs.len();
    let atoms_dir_bytes = atom_count * CONTENT_ATOM_LEN;
    let mut cursor = TURN_FRAME_HEADER_LEN + atoms_dir_bytes;

    let tid_bytes = turn_id.as_bytes();
    let turn_id_span = if tid_bytes.is_empty() {
        RelSpan32::EMPTY
    } else {
        let sp = RelSpan32::new(cursor as u32, tid_bytes.len() as u32);
        cursor += tid_bytes.len();
        sp
    };

    let ptid_bytes = parent_turn_id.unwrap_or("").as_bytes();
    let parent_turn_id_span = if ptid_bytes.is_empty() {
        RelSpan32::EMPTY
    } else {
        let sp = RelSpan32::new(cursor as u32, ptid_bytes.len() as u32);
        cursor += ptid_bytes.len();
        sp
    };

    let content_bytes = content_utf8.as_bytes();
    let content_utf8_span = if content_bytes.is_empty() {
        RelSpan32::EMPTY
    } else {
        let sp = RelSpan32::new(cursor as u32, content_bytes.len() as u32);
        cursor += content_bytes.len();
        sp
    };

    let meta_bytes = canon_meta_str.as_bytes();
    let canon_meta_json_span = if meta_bytes.is_empty() {
        RelSpan32::EMPTY
    } else {
        let sp = RelSpan32::new(cursor as u32, meta_bytes.len() as u32);
        cursor += meta_bytes.len();
        sp
    };

    let mut atoms = Vec::with_capacity(atom_count);
    for (kind, flags, payload) in &atom_specs {
        let off = cursor as u32;
        let len = payload.len() as u32;
        let atom_crc32c = crc32c(payload);
        atoms.push(ContentAtomV1 {
            kind: *kind,
            flags: *flags,
            rel_off: off,
            rel_len: len,
            atom_crc32c,
        });
        cursor += payload.len();
    }

    let blob_table_bytes = blob_refs.len() * BLOB_REF_STRIDE;
    cursor += blob_table_bytes;

    let payload_len = cursor - TURN_FRAME_HEADER_LEN;
    let total_padded_bytes = align_up_64(cursor);
    let mut frame = vec![0_u8; total_padded_bytes];

    // Write ContentAtomV1 table at byte 64.
    for (idx, atom) in atoms.iter().enumerate() {
        let start = TURN_FRAME_HEADER_LEN + idx * CONTENT_ATOM_LEN;
        frame[start..start + CONTENT_ATOM_LEN].copy_from_slice(&atom.encode());
    }
    // Write spans.
    if !turn_id_span.is_empty() {
        let s = turn_id_span.off as usize;
        frame[s..s + tid_bytes.len()].copy_from_slice(tid_bytes);
    }
    if !parent_turn_id_span.is_empty() {
        let s = parent_turn_id_span.off as usize;
        frame[s..s + ptid_bytes.len()].copy_from_slice(ptid_bytes);
    }
    if !content_utf8_span.is_empty() {
        let s = content_utf8_span.off as usize;
        frame[s..s + content_bytes.len()].copy_from_slice(content_bytes);
    }
    if !canon_meta_json_span.is_empty() {
        let s = canon_meta_json_span.off as usize;
        frame[s..s + meta_bytes.len()].copy_from_slice(meta_bytes);
    }
    for (atom, (_, _, payload)) in atoms.iter().zip(&atom_specs) {
        let s = atom.rel_off as usize;
        frame[s..s + payload.len()].copy_from_slice(payload);
    }
    let blob_start = TURN_FRAME_HEADER_LEN + payload_len - blob_table_bytes;
    for (idx, sha) in blob_refs.iter().enumerate() {
        let s = blob_start + idx * BLOB_REF_STRIDE;
        frame[s..s + BLOB_REF_STRIDE].copy_from_slice(sha.as_bytes());
    }

    let payload_crc32c = crc32c(&frame[TURN_FRAME_HEADER_LEN..TURN_FRAME_HEADER_LEN + payload_len]);
    let mut role_and_flags = encode_turn_role(role);
    if !blob_refs.is_empty() {
        role_and_flags |= FLAG_HAS_BLOBS;
    }
    if !atoms.is_empty() {
        role_and_flags |= FLAG_PRE_ESCAPED_ATOMS;
    }
    if has_encrypted_reasoning {
        role_and_flags |= FLAG_ENCRYPTED_REASONING;
    }

    let hdr = TurnFrameHeaderV1 {
        frame_magic: FRAME_MAGIC,
        record_kind: record_kind.as_u16(),
        role_and_flags,
        total_padded_bytes: total_padded_bytes as u32,
        payload_len: payload_len as u32,
        atom_count: atom_count as u32,
        turn_id_span,
        parent_turn_id_span,
        content_utf8_span,
        canon_meta_json_span,
        blob_ref_count: blob_refs.len() as u32,
        payload_crc32c,
        header_crc32c: 0,
    };
    frame[..TURN_FRAME_HEADER_LEN].copy_from_slice(&hdr.encode());

    let spine_flags = ((role_and_flags >> 3) & 0xFF) as u8;
    Ok((frame, payload_crc32c, spine_flags))
}

/// Encode a `Turn` into a `64B`-aligned `RecordKind::Turn` frame.
pub fn encode_turn_frame(turn: &Turn) -> Result<(Vec<u8>, u32, u8), SlabError> {
    encode_record_frame(
        RecordKind::Turn,
        turn.role,
        &turn.id,
        turn.parent_id.as_deref(),
        &turn.content,
        turn.metadata.as_ref(),
        &[],
    )
}

/// Read-only `PROT_READ` handle to one `.slab` extent inside a lineage chain.
#[derive(Debug, Clone)]
pub struct ExtentReadView {
    pub path: PathBuf,
    pub header: SlabHeaderV1,
    pub cutoff_bytes: u32,
    pub is_head: bool,
    segment: Arc<MmapSegment>,
}

impl ExtentReadView {
    /// Map an existing `.slab` file read-only (`O_NOFOLLOW`, `S_IFREG`, immediate `close(fd)`).
    pub fn open(path: &Path, cutoff_bytes: u32, is_head: bool) -> Result<Self, SlabError> {
        let min_len = (SLAB_HEADER_LEN as u32).max(cutoff_bytes) as usize;
        let segment = MmapSegment::map_readonly(path, Some(min_len))?;
        let header = SlabHeaderV1::decode(&segment.as_bytes()[..SLAB_HEADER_LEN])?;
        let effective_cutoff = if is_head && cutoff_bytes == 0 {
            segment.len() as u32
        } else {
            cutoff_bytes.max(SLAB_HEADER_LEN as u32)
        };
        Ok(Self {
            path: path.to_path_buf(),
            header,
            cutoff_bytes: effective_cutoff,
            is_head,
            segment,
        })
    }

    pub fn segment(&self) -> &Arc<MmapSegment> {
        &self.segment
    }

    pub fn effective_len(&self) -> usize {
        if self.is_head {
            self.segment.len()
        } else {
            (self.cutoff_bytes as usize).min(self.segment.len())
        }
    }

    pub fn frame_bytes(&self, off: u32, len: u32) -> Result<&[u8], SlabError> {
        let end = off.checked_add(len).ok_or(SlabError::FrameOutOfBounds {
            off,
            end: u32::MAX,
            limit: self.effective_len(),
        })?;
        let limit = self.effective_len();
        if (end as usize) > limit {
            return Err(SlabError::FrameOutOfBounds { off, end, limit });
        }
        Ok(&self.segment.as_bytes()[off as usize..end as usize])
    }

    pub fn verify_frame(&self, off: u32, len: u32) -> Result<TurnFrameView<'_>, SlabError> {
        let slice = self.frame_bytes(off, len)?;
        TurnFrameView::parse_and_verify(slice)
    }

    pub fn advise_cold(&self) {
        self.segment.advise_cold();
    }

    pub fn advise_willneed(&self) {
        self.segment.advise_willneed();
    }
}

/// Immutable, `Arc`-shareable snapshot of `1..=8` `PROT_READ` extents.
///
/// Shared directly between the main session writer and zero-Tokio `/btw` reader
/// threads with zero physical page duplication (`Arc<MmapSegment>`).
#[derive(Debug, Clone)]
pub struct LineageSnapshot {
    pub manifest: BranchManifestV1,
    pub extents: Vec<ExtentReadView>,
}

impl LineageSnapshot {
    /// Zero-copy validated frame lookup for `entry`, verifying `entry_crc32c`
    /// against `frame.header.payload_crc32c`.
    pub fn frame_view(&self, entry: &SpineEntryV1) -> Result<TurnFrameView<'_>, SlabError> {
        let ext_idx = entry.ext_id() as usize;
        let extent = self.extents.get(ext_idx).ok_or(SlabError::MissingExtent {
            ext_id: entry.ext_id(),
            extent_count: self.extents.len(),
        })?;
        let view = extent.verify_frame(entry.off, entry.len)?;
        entry.verify_frame_crc(view.header.payload_crc32c)?;
        Ok(view)
    }

    pub fn extent_count(&self) -> usize {
        self.extents.len()
    }

    pub fn advise_cold(&self) {
        for ext in &self.extents {
            ext.advise_cold();
        }
    }

    pub fn advise_willneed(&self) {
        for ext in &self.extents {
            ext.advise_willneed();
        }
    }
}

/// Cross-process read-only view of a slab session directory (zero lingering read FDs).
#[derive(Debug, Clone)]
pub struct LineageReader {
    pub session_dir: PathBuf,
    pub spine_header: SpineHeaderV1,
    pub snapshot: Arc<LineageSnapshot>,
    pub spine: SpineIndex,
    pub torn_tail_bytes: usize,
}

impl LineageReader {
    /// Open `session_dir` read-only, mapping all extents `PROT_READ | MAP_SHARED`,
    /// closing all FDs immediately, and recovering the maximal contiguous valid
    /// `SpineEntryV1` prefix (halting cleanly on any torn tail).
    pub fn open(session_dir: &Path) -> Result<Self, SlabError> {
        let manifest = read_manifest(session_dir)?;
        let extents = map_manifest_extents(session_dir, &manifest)?;
        let snapshot = Arc::new(LineageSnapshot { manifest, extents });

        let spine_bytes = read_spine_file_bytes(&session_dir.join(SESSION_SPINE_FILE))?;
        let snap_ref = Arc::clone(&snapshot);
        let (spine_header, entries, torn_tail_bytes) =
            recover_spine_bytes(&spine_bytes, |entry| snap_ref.frame_view(entry).is_ok())?;

        Ok(Self {
            session_dir: session_dir.to_path_buf(),
            spine_header,
            snapshot,
            spine: SpineIndex::from_entries(entries),
            torn_tail_bytes,
        })
    }

    /// Lazy zero-copy iterator over all committed `TurnFrameView<'_>` records.
    pub fn iter_frames(&self) -> impl Iterator<Item = (SpineEntryV1, TurnFrameView<'_>)> {
        self.spine.entries().iter().filter_map(|&entry| {
            self.snapshot
                .frame_view(&entry)
                .ok()
                .map(|view| (entry, view))
        })
    }

    /// Lazy zero-copy iterator over `RecordKind::Turn` frames only.
    pub fn iter_turns(&self) -> impl Iterator<Item = (SpineEntryV1, TurnFrameView<'_>)> {
        self.iter_frames()
            .filter(|(e, _)| matches!(e.record_kind(), Ok(RecordKind::Turn)))
    }
}

/// Single-writer owner for a Non-Shrinking WORM slab session directory.
#[derive(Debug)]
pub struct LineageWriter {
    session_dir: PathBuf,
    manifest: BranchManifestV1,
    spine_header: SpineHeaderV1,
    parent_extents: Vec<ExtentReadView>,
    head_file: File,
    head_path: PathBuf,
    head_header: SlabHeaderV1,
    head_len: u32,
    head_segment: Arc<MmapSegment>,
    spine_file: File,
    spine: SpineIndex,
    next_seq_delta: u32,
    next_node_id: u32,
}

impl LineageWriter {
    /// Create a brand-new root slab session directory (`0700` dir, `0600` files).
    pub fn create(
        session_dir: &Path,
        session_id: &str,
        created_at_ms: u64,
    ) -> Result<Self, SlabError> {
        ensure_private_dir(session_dir)?;
        ensure_private_dir(&session_dir.join(DEPS_DIR_NAME))?;

        let head_uuid = generate_uuid_16();
        let head_header =
            SlabHeaderV1::new(page_align_log2(), head_uuid, [0_u8; 16], created_at_ms, 0);
        let head_path = session_dir.join(HEAD_SLAB_FILE);
        let head_file = create_slab_file(&head_path, &head_header)?;
        let head_segment = MmapSegment::map_readonly(&head_path, Some(SLAB_HEADER_LEN))?;

        let desc = ExtentDescriptorV1 {
            slab_uuid: head_uuid,
            cutoff_bytes: SLAB_HEADER_LEN as u32,
            flags: EXTENT_FLAG_HEAD,
        };
        let manifest = BranchManifestV1::new(&[desc])?;
        write_manifest_atomic(session_dir, &manifest)?;

        let spine_header = SpineHeaderV1::new(1, session_id_hash128(session_id), 0, created_at_ms)?;
        let spine_file = create_spine_file(&session_dir.join(SESSION_SPINE_FILE), &spine_header)?;

        Ok(Self {
            session_dir: session_dir.to_path_buf(),
            manifest,
            spine_header,
            parent_extents: Vec::new(),
            head_file,
            head_path,
            head_header,
            head_len: SLAB_HEADER_LEN as u32,
            head_segment,
            spine_file,
            spine: SpineIndex::default(),
            next_seq_delta: 1,
            next_node_id: 1,
        })
    }

    /// Re-open an existing slab session directory for single-writer appending,
    /// recovering cleanly past any torn spine tail (never calling `ftruncate` on `.slab`!).
    pub fn open(session_dir: &Path) -> Result<Self, SlabError> {
        let reader = LineageReader::open(session_dir)?;
        let extent_count = reader.snapshot.extents.len();
        if extent_count == 0 {
            return Err(SlabError::InvalidState("empty extent chain".into()));
        }
        let head_idx = extent_count - 1;
        let head_view = reader.snapshot.extents[head_idx].clone();
        let parent_extents = reader.snapshot.extents[..head_idx].to_vec();

        let head_path = session_dir.join(HEAD_SLAB_FILE);
        let head_file = open_slab_rw(&head_path)?;
        let head_file_len = u32::try_from(head_file.metadata()?.len()).unwrap_or(u32::MAX);
        let head_len = align_up_64(head_file_len as usize) as u32;
        if head_len > head_file_len {
            let pad = vec![0_u8; (head_len - head_file_len) as usize];
            pwrite_all(&head_file, head_file_len as u64, &pad)?;
        }
        let head_segment = MmapSegment::map_readonly(&head_path, Some(head_len as usize))?;
        let spine_file = open_spine_rw(&session_dir.join(SESSION_SPINE_FILE))?;

        let next_seq_delta = reader
            .spine
            .entries()
            .iter()
            .map(|e| e.seq_delta)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let next_node_id = reader
            .spine
            .entries()
            .iter()
            .map(|e| e.node_id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);

        Ok(Self {
            session_dir: session_dir.to_path_buf(),
            manifest: reader.snapshot.manifest,
            spine_header: reader.spine_header,
            parent_extents,
            head_file,
            head_path,
            head_header: head_view.header,
            head_len,
            head_segment,
            spine_file,
            spine: reader.spine,
            next_seq_delta,
            next_node_id,
        })
    }

    pub fn session_dir(&self) -> &Path {
        &self.session_dir
    }

    pub fn manifest(&self) -> &BranchManifestV1 {
        &self.manifest
    }

    pub fn head_len(&self) -> u32 {
        self.head_len
    }

    pub fn head_segment(&self) -> &Arc<MmapSegment> {
        &self.head_segment
    }

    pub fn spine(&self) -> &SpineIndex {
        &self.spine
    }

    pub fn extent_count(&self) -> usize {
        self.parent_extents.len() + 1
    }

    /// Zero-copy validated frame lookup borrowing directly from `&self` (no `Arc` clone).
    pub fn frame_view(&self, entry: &SpineEntryV1) -> Result<TurnFrameView<'_>, SlabError> {
        let ext_idx = entry.ext_id() as usize;
        let head_idx = self.parent_extents.len();
        let view = if ext_idx == head_idx {
            let end = entry
                .off
                .checked_add(entry.len)
                .ok_or(SlabError::FrameOutOfBounds {
                    off: entry.off,
                    end: u32::MAX,
                    limit: self.head_segment.len(),
                })?;
            let limit = (self.head_len as usize).min(self.head_segment.len());
            if (end as usize) > limit {
                return Err(SlabError::FrameOutOfBounds {
                    off: entry.off,
                    end,
                    limit,
                });
            }
            let slice = &self.head_segment.as_bytes()[entry.off as usize..end as usize];
            TurnFrameView::parse_and_verify(slice)?
        } else {
            let extent = self
                .parent_extents
                .get(ext_idx)
                .ok_or(SlabError::MissingExtent {
                    ext_id: entry.ext_id(),
                    extent_count: self.extent_count(),
                })?;
            extent.verify_frame(entry.off, entry.len)?
        };
        entry.verify_frame_crc(view.header.payload_crc32c)?;
        Ok(view)
    }

    /// Lazy zero-copy iterator over all `RecordKind::Turn` frames in this writer.
    pub fn iter_turns(&self) -> impl Iterator<Item = (SpineEntryV1, TurnFrameView<'_>)> {
        self.spine.entries().iter().filter_map(|&entry| {
            if !matches!(entry.record_kind(), Ok(RecordKind::Turn)) {
                return None;
            }
            self.frame_view(&entry).ok().map(|view| (entry, view))
        })
    }

    /// Reclaim clean pages across all extents when hibernating a page.
    pub fn advise_cold(&self) {
        for ext in &self.parent_extents {
            ext.advise_cold();
        }
        self.head_segment.advise_cold();
    }

    /// Re-activate clean pages across all extents when waking a page.
    pub fn advise_willneed(&self) {
        for ext in &self.parent_extents {
            ext.advise_willneed();
        }
        self.head_segment.advise_willneed();
    }

    /// Crash-atomic commit: `preallocate_append` -> `pwrite_all(frame)` (advancing
    /// `st_size`) -> remap `Arc<MmapSegment>` on growth -> `pwrite_all(32B SpineEntryV1)`.
    pub fn append_encoded_frame(
        &mut self,
        record_kind: RecordKind,
        ts_ms: u64,
        parent_node_id: Option<u32>,
        frame_bytes: &[u8],
        payload_crc32c: u32,
        spine_flags: u8,
    ) -> Result<SpineEntryV1, SlabError> {
        let len = u32::try_from(frame_bytes.len())
            .map_err(|_| SlabError::InvalidState("frame exceeds u32 length".into()))?;
        let off = self.head_len;
        let new_end = off
            .checked_add(len)
            .ok_or_else(|| SlabError::InvalidState("head extent overflowed u32".into()))?;

        // 1. Best-effort preallocation + positional write advancing `st_size` FIRST.
        let _ = preallocate_append(&self.head_file, u64::from(len));
        pwrite_all(&self.head_file, u64::from(off), frame_bytes)?;
        self.head_len = new_end;

        // 2. Dynamic `Arc<MmapSegment>` remap on growth (existing `Arc`s stay live!).
        if (new_end as usize) > self.head_segment.len() {
            self.head_segment = MmapSegment::map_readonly(&self.head_path, Some(new_end as usize))?;
        }

        // 3. Construct & commit exact 32-byte `SpineEntryV1` LAST (commit point).
        let head_ext_id = self.parent_extents.len() as u8;
        let seq_delta = self.next_seq_delta;
        let node_id = self.next_node_id;
        let parent_id = parent_node_id.unwrap_or(u32::MAX);
        let entry = SpineEntryV1::new(
            ts_ms,
            head_ext_id,
            record_kind,
            spine_flags,
            seq_delta,
            node_id,
            parent_id,
            off,
            len,
            payload_crc32c,
        )?;
        let entry_idx = self.spine.len();
        write_spine_entry(&self.spine_file, entry_idx, &entry)?;

        self.spine.push(entry);
        self.next_seq_delta = self.next_seq_delta.saturating_add(1);
        self.next_node_id = self.next_node_id.saturating_add(1);
        self.manifest.extents[head_ext_id as usize].cutoff_bytes = self.head_len;
        Ok(entry)
    }

    /// Append a [`Turn`] as a `64B`-aligned `RecordKind::Turn` frame.
    pub fn append_turn(
        &mut self,
        turn: &Turn,
        parent_node_id: Option<u32>,
    ) -> Result<SpineEntryV1, SlabError> {
        let (frame, payload_crc, flags) = encode_turn_frame(turn)?;
        self.append_encoded_frame(
            RecordKind::Turn,
            turn.created_at_ms,
            parent_node_id,
            &frame,
            payload_crc,
            flags,
        )
    }

    /// Append any of the 8 [`RecordKind`]s (Event, OpStart, OpFinish, Compaction, Budget, Handoff, TreeMeta).
    pub fn append_record(
        &mut self,
        record_kind: RecordKind,
        ts_ms: u64,
        record_id: &str,
        parent_node_id: Option<u32>,
        content_utf8: &str,
        metadata: Option<&Value>,
    ) -> Result<SpineEntryV1, SlabError> {
        let (frame, payload_crc, flags) = encode_record_frame(
            record_kind,
            TurnRole::System,
            record_id,
            None,
            content_utf8,
            metadata,
            &[],
        )?;
        self.append_encoded_frame(
            record_kind,
            ts_ms,
            parent_node_id,
            &frame,
            payload_crc,
            flags,
        )
    }

    /// Sync the durable head file, spine file, and `branch.manifest` to disk.
    pub fn sync_all(&mut self) -> Result<(), SlabError> {
        self.head_file.sync_data()?;
        self.spine_file.sync_data()?;
        let head_idx = self.parent_extents.len();
        self.manifest.extents[head_idx].cutoff_bytes = self.head_len;
        write_manifest_atomic(&self.session_dir, &self.manifest)?;
        Ok(())
    }

    /// Produce an O(1) `Arc`-cloned [`LineageSnapshot`] + `Arc<[SpineEntryV1]>`
    /// for concurrent in-process `/btw` readers.
    pub fn snapshot(&self) -> (Arc<LineageSnapshot>, Arc<[SpineEntryV1]>) {
        let mut extents = self.parent_extents.clone();
        extents.push(ExtentReadView {
            path: self.head_path.clone(),
            header: self.head_header,
            cutoff_bytes: self.head_len,
            is_head: true,
            segment: Arc::clone(&self.head_segment),
        });
        let snap = Arc::new(LineageSnapshot {
            manifest: self.manifest,
            extents,
        });
        let entries: Arc<[SpineEntryV1]> = Arc::from(self.spine.entries());
        (snap, entries)
    }

    /// Fork this session at `up_to_entries` (or full spine if `None`) into `dest_dir`
    /// using `fs::hard_link` (+ `EXDEV` range-copy fallback) and `MAX_EXTENT_CHAIN = 8`
    /// tiny-tail coalescing (never copying heavy `>= 256 KiB` root prefixes!).
    pub fn fork_to(
        &self,
        dest_dir: &Path,
        child_session_id: &str,
        up_to_entries: Option<usize>,
        link_mode: LinkMode,
    ) -> Result<Self, SlabError> {
        ensure_private_dir(dest_dir)?;
        let dest_deps = dest_dir.join(DEPS_DIR_NAME);
        ensure_private_dir(&dest_deps)?;

        let (snap, all_entries) = self.snapshot();
        let entry_limit = up_to_entries
            .unwrap_or(all_entries.len())
            .min(all_entries.len());
        let mut child_entries = all_entries[..entry_limit].to_vec();

        // Collect all source extents with their frozen cutoffs.
        let mut source_chain: Vec<(ExtentReadView, u32)> = snap
            .extents
            .iter()
            .enumerate()
            .map(|(idx, view)| {
                let cutoff = if idx + 1 == snap.extents.len() {
                    self.head_len
                } else {
                    view.cutoff_bytes
                };
                (view.clone(), cutoff)
            })
            .collect();

        // Drop an empty trailing head extent (only 64B header, 0 frames written) if nothing references it.
        if source_chain.len() > 1 {
            let last_idx = source_chain.len() - 1;
            let last_referenced = child_entries
                .iter()
                .any(|e| usize::from(e.ext_id()) == last_idx);
            if source_chain[last_idx].1 <= SLAB_HEADER_LEN as u32 && !last_referenced {
                source_chain.pop();
            }
        }

        // Enforce `MAX_EXTENT_CHAIN = 8` (at most 7 inherited parent extents + 1 fresh head.slab).
        let max_parents = MAX_EXTENT_CHAIN - 1;
        let mut child_parent_descs: Vec<ExtentDescriptorV1> = Vec::new();
        let mut child_parent_views: Vec<ExtentReadView> = Vec::new();

        if source_chain.len() <= max_parents {
            for (view, cutoff) in &source_chain {
                let uuid = view.header.slab_uuid;
                let dst = dest_deps.join(format!("{}.slab", format_uuid_hex(&uuid)));
                link_or_copy_extent(&view.path, &dst, *cutoff, link_mode)?;
                let mapped = ExtentReadView::open(&dst, *cutoff, false)?;
                child_parent_descs.push(ExtentDescriptorV1 {
                    slab_uuid: uuid,
                    cutoff_bytes: *cutoff,
                    flags: EXTENT_FLAG_READONLY,
                });
                child_parent_views.push(mapped);
            }
        } else {
            // Find the split point: keep heavy `>= 256 KiB` root prefixes hard-linked untouched
            // and coalesce tiny tail extents (`< 256 KiB`) into a single merged extent so
            // `child_parent_descs.len() <= 7` (`total <= 8` including fresh `head.slab`).
            let keep_count = choose_coalesce_split(&source_chain, max_parents);
            for (view, cutoff) in &source_chain[..keep_count] {
                let uuid = view.header.slab_uuid;
                let dst = dest_deps.join(format!("{}.slab", format_uuid_hex(&uuid)));
                link_or_copy_extent(&view.path, &dst, *cutoff, link_mode)?;
                let mapped = ExtentReadView::open(&dst, *cutoff, false)?;
                child_parent_descs.push(ExtentDescriptorV1 {
                    slab_uuid: uuid,
                    cutoff_bytes: *cutoff,
                    flags: EXTENT_FLAG_READONLY,
                });
                child_parent_views.push(mapped);
            }

            // Coalesce `source_chain[keep_count..]` into one fresh WORM extent at slot `keep_count`.
            let merged_uuid = generate_uuid_16();
            let parent_uuid = child_parent_descs
                .last()
                .map(|d| d.slab_uuid)
                .unwrap_or([0_u8; 16]);
            let parent_cutoff = child_parent_descs
                .last()
                .map(|d| d.cutoff_bytes)
                .unwrap_or(0);
            let merged_hdr = SlabHeaderV1::new(
                page_align_log2(),
                merged_uuid,
                parent_uuid,
                now_unix_ms(),
                parent_cutoff,
            );
            let merged_path = dest_deps.join(format!("{}.slab", format_uuid_hex(&merged_uuid)));
            let merged_file = create_slab_file(&merged_path, &merged_hdr)?;
            let mut merged_cursor = SLAB_HEADER_LEN as u32;

            // Map `(old_ext_id, old_off) -> new_off` inside `merged_path`.
            let mut remap: BTreeMap<(u8, u32), (u32, u32)> = BTreeMap::new();
            for entry in &child_entries {
                let old_ext = entry.ext_id() as usize;
                if old_ext < keep_count {
                    continue;
                }
                let key = (entry.ext_id(), entry.off);
                if remap.contains_key(&key) {
                    continue;
                }
                let frame_view = snap.frame_view(entry)?;
                let raw = frame_view.raw_bytes();
                pwrite_all(&merged_file, u64::from(merged_cursor), raw)?;
                remap.insert(key, (merged_cursor, frame_view.header.payload_crc32c));
                merged_cursor = merged_cursor.checked_add(raw.len() as u32).ok_or_else(|| {
                    SlabError::InvalidState("coalesced extent overflowed u32".into())
                })?;
            }
            merged_file.sync_data()?;
            drop(merged_file);

            let new_ext_id = keep_count as u8;
            for entry in &mut child_entries {
                if (entry.ext_id() as usize) >= keep_count {
                    let &(new_off, payload_crc) =
                        remap.get(&(entry.ext_id(), entry.off)).ok_or_else(|| {
                            SlabError::InvalidState("missing remapped coalesced offset".into())
                        })?;
                    *entry = SpineEntryV1::new(
                        entry.ts_ms(),
                        new_ext_id,
                        entry.record_kind()?,
                        entry.flags(),
                        entry.seq_delta,
                        entry.node_id,
                        entry.parent_id,
                        new_off,
                        entry.len,
                        payload_crc,
                    )?;
                }
            }

            let mapped = ExtentReadView::open(&merged_path, merged_cursor, false)?;
            child_parent_descs.push(ExtentDescriptorV1 {
                slab_uuid: merged_uuid,
                cutoff_bytes: merged_cursor,
                flags: EXTENT_FLAG_READONLY,
            });
            child_parent_views.push(mapped);
        }

        // Create fresh empty `head.slab` for the child branch.
        let head_uuid = generate_uuid_16();
        let last_parent_uuid = child_parent_descs
            .last()
            .map(|d| d.slab_uuid)
            .unwrap_or([0_u8; 16]);
        let last_parent_cutoff = child_parent_descs
            .last()
            .map(|d| d.cutoff_bytes)
            .unwrap_or(0);
        let now_ms = now_unix_ms();
        let head_header = SlabHeaderV1::new(
            page_align_log2(),
            head_uuid,
            last_parent_uuid,
            now_ms,
            last_parent_cutoff,
        );
        let head_path = dest_dir.join(HEAD_SLAB_FILE);
        let head_file = create_slab_file(&head_path, &head_header)?;
        let head_segment = MmapSegment::map_readonly(&head_path, Some(SLAB_HEADER_LEN))?;

        let mut all_descs = child_parent_descs;
        all_descs.push(ExtentDescriptorV1 {
            slab_uuid: head_uuid,
            cutoff_bytes: SLAB_HEADER_LEN as u32,
            flags: EXTENT_FLAG_HEAD,
        });
        let manifest = BranchManifestV1::new(&all_descs)?;
        write_manifest_atomic(dest_dir, &manifest)?;

        let spine_header = SpineHeaderV1::new(
            all_descs.len() as u16,
            session_id_hash128(child_session_id),
            self.spine_header.base_seq,
            now_ms,
        )?;
        let spine_file = create_spine_file(&dest_dir.join(SESSION_SPINE_FILE), &spine_header)?;
        for (idx, entry) in child_entries.iter().enumerate() {
            write_spine_entry(&spine_file, idx, entry)?;
        }
        write_spine_header(&spine_file, &spine_header)?;

        let next_seq_delta = child_entries
            .iter()
            .map(|e| e.seq_delta)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let next_node_id = child_entries
            .iter()
            .map(|e| e.node_id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);

        Ok(Self {
            session_dir: dest_dir.to_path_buf(),
            manifest,
            spine_header,
            parent_extents: child_parent_views,
            head_file,
            head_path,
            head_header,
            head_len: SLAB_HEADER_LEN as u32,
            head_segment,
            spine_file,
            spine: SpineIndex::from_entries(child_entries),
            next_seq_delta,
            next_node_id,
        })
    }
}

/// Choose how many leading extents to keep hard-linked untouched (`<= max_parents - 1`)
/// before coalescing the tiny tail deltas into a single merged extent.
fn choose_coalesce_split(source_chain: &[(ExtentReadView, u32)], max_parents: usize) -> usize {
    let max_keep = max_parents.saturating_sub(1);
    // Prefer keeping every heavy `>= 256 KiB` prefix extent untouched (up to `max_keep`).
    let mut keep = 0_usize;
    for (idx, (_, cutoff)) in source_chain.iter().enumerate() {
        if idx >= max_keep {
            break;
        }
        if *cutoff >= TINY_TAIL_COALESCE_BYTES {
            keep = idx + 1;
        } else {
            break;
        }
    }
    if keep == 0 {
        // Keep the oldest root extent if it is larger than the rest, or coalesce everything
        // from the first tiny tail while ensuring at least 2 tail extents get merged.
        keep = max_keep.min(source_chain.len().saturating_sub(2));
    }
    keep.min(max_keep)
}

/// Link `src` to `dst` via `fs::hard_link` (`0` data copy), falling back to a
/// bounded `[0..cutoff_bytes)` range copy on `EXDEV` (cross-device link).
pub fn link_or_copy_extent(
    src: &Path,
    dst: &Path,
    cutoff_bytes: u32,
    mode: LinkMode,
) -> io::Result<bool> {
    if dst.exists() {
        return Ok(true);
    }
    if mode == LinkMode::HardLinkWithExdevFallback {
        match fs::hard_link(src, dst) {
            Ok(()) => return Ok(true),
            Err(err) if is_exdev(&err) => {}
            Err(err) => return Err(err),
        }
    }
    // Bounded WORM range copy `[0..cutoff_bytes)` into temp file + atomic rename.
    let tmp = dst.with_extension(format!("copy-{}.tmp", std::process::id()));
    let mut in_opts = OpenOptions::new();
    in_opts.read(true);
    #[cfg(unix)]
    in_opts.custom_flags(libc::O_NOFOLLOW);
    let mut reader = in_opts.open(src)?;
    let mut out_opts = OpenOptions::new();
    out_opts.write(true).create_new(true);
    #[cfg(unix)]
    out_opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let mut writer = out_opts.open(&tmp)?;

    let res = (|| -> io::Result<()> {
        let mut remaining = u64::from(cutoff_bytes.max(SLAB_HEADER_LEN as u32));
        let mut buf = [0_u8; 64 * 1024];
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            let n = reader.read(&mut buf[..to_read])?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
            remaining -= n as u64;
        }
        writer.flush()?;
        writer.sync_data()?;
        Ok(())
    })();
    drop(writer);
    if let Err(err) = res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    fs::rename(&tmp, dst)?;
    Ok(false)
}

fn is_exdev(err: &io::Error) -> bool {
    #[cfg(unix)]
    if err.raw_os_error() == Some(libc::EXDEV) {
        return true;
    }
    err.kind() == io::ErrorKind::CrossesDevices
}

pub(crate) fn create_slab_file(path: &Path, header: &SlabHeaderV1) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let file = opts.open(path)?;
    pwrite_all(&file, 0, &header.encode())?;
    Ok(file)
}

fn open_slab_rw(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW);
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "slab path is not a regular file",
        ));
    }
    Ok(file)
}

pub(crate) fn read_manifest(session_dir: &Path) -> Result<BranchManifestV1, SlabError> {
    let path = session_dir.join(BRANCH_MANIFEST_FILE);
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW);
    let mut file = opts.open(&path)?;
    if !file.metadata()?.is_file() {
        return Err(SlabError::InvalidState(
            "branch.manifest is not a regular file".into(),
        ));
    }
    let mut buf = [0_u8; BRANCH_MANIFEST_LEN];
    file.read_exact(&mut buf)?;
    Ok(BranchManifestV1::decode(&buf)?)
}

pub(crate) fn write_manifest_atomic(
    session_dir: &Path,
    manifest: &BranchManifestV1,
) -> Result<(), SlabError> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = session_dir.join(format!(".branch.manifest.{}.{seq}.tmp", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let mut file = opts.open(&tmp)?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(&manifest.encode())?;
        file.flush()?;
        file.sync_data()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    fs::rename(&tmp, session_dir.join(BRANCH_MANIFEST_FILE))?;
    Ok(())
}

pub(crate) fn map_manifest_extents(
    session_dir: &Path,
    manifest: &BranchManifestV1,
) -> Result<Vec<ExtentReadView>, SlabError> {
    let active = manifest.active_extents();
    let mut extents = Vec::with_capacity(active.len());
    for (idx, desc) in active.iter().enumerate() {
        let is_head = desc.is_head() || idx + 1 == active.len();
        let path = if is_head {
            session_dir.join(HEAD_SLAB_FILE)
        } else {
            session_dir
                .join(DEPS_DIR_NAME)
                .join(format!("{}.slab", format_uuid_hex(&desc.slab_uuid)))
        };
        let view = ExtentReadView::open(&path, desc.cutoff_bytes, is_head)?;
        if view.header.slab_uuid != desc.slab_uuid {
            return Err(SlabError::InvalidState(format!(
                "extent {idx} UUID mismatch between manifest and slab header"
            )));
        }
        extents.push(view);
    }
    Ok(extents)
}

pub(crate) fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "slab directory is not a regular directory",
            ));
        }
        let mut perms = meta.permissions();
        if perms.mode() & 0o077 != 0 {
            perms.set_mode(0o700);
            fs::set_permissions(path, perms)?;
        }
    }
    Ok(())
}

pub(crate) fn generate_uuid_16() -> [u8; 16] {
    let mut bytes = [0_u8; 16];
    if getrandom::getrandom(&mut bytes).is_err() {
        static FALLBACK: AtomicU64 = AtomicU64::new(1);
        let seq = FALLBACK.fetch_add(1, Ordering::Relaxed);
        let ts = now_unix_ms();
        bytes[0..8].copy_from_slice(&ts.to_le_bytes());
        bytes[8..16].copy_from_slice(&(seq ^ u64::from(std::process::id())).to_le_bytes());
    }
    bytes
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}
