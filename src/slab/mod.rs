//! Asymmetric Non-Shrinking WORM `PROT_READ` Physical-Memory Engine (`SlabABI v1`).
//!
//! All OS virtual-memory syscalls are isolated inside [`vm`] (`<= 240 LOC`), and
//! optional native Raisin FFI declarations are isolated inside [`ffi`] (`<= 120 LOC`);
//! every other submodule (`abi`, `extent`, `spine`, `gc`, `roslab`) carries
//! `#![forbid(unsafe_code)]`.

pub mod abi;
pub mod extent;
pub mod ffi;
pub mod gc;
pub mod roslab;
pub mod spine;
pub mod usage_ffi;
pub mod vm;

pub use abi::{
    AbiError, BRANCH_MAGIC, BRANCH_MANIFEST_LEN, BranchManifestV1, CONTENT_ATOM_LEN,
    ContentAtomKind, ContentAtomV1, EXTENT_DESCRIPTOR_LEN, EXTENT_FLAG_HEAD, EXTENT_FLAG_READONLY,
    ExtentDescriptorV1, FLAG_ENCRYPTED_REASONING, FLAG_HAS_BLOBS, FLAG_PRE_ESCAPED_ATOMS,
    FRAME_ALIGN, FRAME_MAGIC, MAX_EXTENT_CHAIN, RecordKind, RelSpan32, SLAB_ABI_VERSION,
    SLAB_HEADER_LEN, SLAB_MAGIC, SPINE_ENTRY_LEN, SPINE_HEADER_LEN, SPINE_MAGIC, SlabHeaderV1,
    SpineEntryV1, SpineHeaderV1, TURN_FRAME_HEADER_LEN, TurnFrameHeaderV1, align_up_64,
    count_valid_standalone_spine_entries, crc32c, crc32c_update, decode_turn_role,
    encode_turn_role, format_uuid_hex, parse_uuid_hex,
};
pub use extent::{
    BRANCH_MANIFEST_FILE, DEPS_DIR_NAME, ExtentReadView, HEAD_SLAB_FILE, LineageReader,
    LineageSnapshot, LineageWriter, LinkMode, SESSION_SPINE_FILE, SlabError,
    TINY_TAIL_COALESCE_BYTES, TurnFrameView, canonicalize_metadata_json, encode_record_frame,
    encode_turn_frame, extract_blob_refs_from_json, link_or_copy_extent,
};
pub use gc::{
    GcCompactReport, SlabGcReport, collect_slab_blob_refs, compact_extent_for_gc,
    gc_unreferenced_deps, scan_slab_file_blob_refs,
};
pub use spine::{SpineIndex, recover_spine_bytes, session_id_hash128};
pub use vm::{MmapSegment, page_align_log2, page_size, trim_allocator_heaps};
