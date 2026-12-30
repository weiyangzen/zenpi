//! Byte-exact Little-Endian `SlabABI v1` wire codecs and Castagnoli CRC32C.
//!
//! Zero implicit C struct padding, zero absolute pointers (`RelSpan32` relative
//! to frame start), decoded identically by Rust `zenpi`, Raisin `stdlib/extent.rsn`,
//! and Lean 4 `V20_22Contracts.lean`.
#![forbid(unsafe_code)]

use thiserror::Error;

use crate::core::TurnRole;

/// Frozen ABI version for `SlabABI v1`.
pub const SLAB_ABI_VERSION: u32 = 1;
/// 8-byte magic header for `.slab` extent files.
pub const SLAB_MAGIC: [u8; 8] = *b"ZPSLAB01";
/// 8-byte magic header for `.spine` index files.
pub const SPINE_MAGIC: [u8; 8] = *b"ZPSPIN01";
/// 8-byte magic header for `branch.manifest` files.
pub const BRANCH_MAGIC: [u8; 8] = *b"ZPBRCH01";
/// 4-byte Little-Endian frame magic (`0x5A504631` = `"ZPF1"` in LE).
pub const FRAME_MAGIC: u32 = 0x5A50_4631;

/// Exact byte sizes of all `SlabABI v1` structures.
pub const SLAB_HEADER_LEN: usize = 64;
pub const TURN_FRAME_HEADER_LEN: usize = 64;
pub const CONTENT_ATOM_LEN: usize = 16;
pub const SPINE_HEADER_LEN: usize = 64;
pub const SPINE_ENTRY_LEN: usize = 32;
pub const EXTENT_DESCRIPTOR_LEN: usize = 24;
pub const BRANCH_MANIFEST_LEN: usize = 256;
/// Maximum number of extents chained in a single branch manifest.
pub const MAX_EXTENT_CHAIN: usize = 8;
/// Mandatory byte alignment for every `TurnFrame` offset and padded size.
pub const FRAME_ALIGN: usize = 64;
/// Fixed ASCII lowercase hex SHA-256 stride for `BlobRef` table entries.
pub const BLOB_REF_STRIDE: usize = 64;

/// `TurnFrameHeaderV1::role_and_flags` bitmasks.
pub const ROLE_MASK: u16 = 0x0007;
pub const FLAG_HAS_BLOBS: u16 = 1 << 3;
pub const FLAG_PRE_ESCAPED_ATOMS: u16 = 1 << 4;
pub const FLAG_ENCRYPTED_REASONING: u16 = 1 << 5;

/// `ExtentDescriptorV1::flags` bitmasks.
pub const EXTENT_FLAG_READONLY: u32 = 1 << 0;
pub const EXTENT_FLAG_HEAD: u32 = 1 << 1;

/// `ContentAtomV1::flags` bitmasks.
pub const ATOM_FLAG_PRE_ESCAPED: u16 = 1 << 0;
pub const ATOM_FLAG_CACHE_ELIGIBLE: u16 = 1 << 1;
pub const ATOM_FLAG_OPAQUE_STATE: u16 = 1 << 2;

/// Castagnoli CRC32C polynomial (`0x82F63B78`, reflected) matching SSE4.2 / ARMv8 CRC32C.
const CRC32C_POLY: u32 = 0x82F6_3B78;

const fn build_crc32c_table() -> [u32; 256] {
    let mut table = [0_u32; 256];
    let mut i = 0_usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut b = 0;
        while b < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ CRC32C_POLY;
            } else {
                crc >>= 1;
            }
            b += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC32C_TABLE: [u32; 256] = build_crc32c_table();

/// Compute incremental Castagnoli CRC32C (`crc32c(b"123456789") == 0xE3069283`).
pub fn crc32c_update(seed: u32, bytes: &[u8]) -> u32 {
    let mut crc = seed ^ 0xFFFF_FFFF;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32C_TABLE[idx];
    }
    crc ^ 0xFFFF_FFFF
}

/// Compute Castagnoli CRC32C over `bytes`.
pub fn crc32c(bytes: &[u8]) -> u32 {
    crc32c_update(0, bytes)
}

/// Round `len` up to the next multiple of `FRAME_ALIGN` (64 bytes).
pub const fn align_up_64(len: usize) -> usize {
    (len + (FRAME_ALIGN - 1)) & !(FRAME_ALIGN - 1)
}

/// Binary decode and validation errors matching `slab_abi_v1.tsv` verdict names.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AbiError {
    #[error("buffer too short or wrong length (expected {expected}, got {actual})")]
    InvalidLength { expected: usize, actual: usize },
    #[error("invalid magic header")]
    ErrMagic,
    #[error("unsupported ABI version {0}")]
    ErrVersion(u32),
    #[error("CRC32C checksum mismatch (expected {expected:#010x}, actual {actual:#010x})")]
    ErrCrc { expected: u32, actual: u32 },
    #[error("alignment violation (must be 64-byte aligned, got {0})")]
    ErrAlign(u32),
    #[error("span out of frame bounds")]
    ErrSpanOob,
    #[error("extent id {0} out of range (must be 0..8)")]
    ErrExtId(u8),
    #[error("invalid record kind {0} (must be 1..=8)")]
    ErrRecordKind(u16),
    #[error("invalid extent count {0} (must be 1..=8)")]
    ErrExtentCount(u32),
}

impl AbiError {
    /// Canonical conformance verdict tag matching `slab_abi_v1.tsv`.
    pub const fn verdict_tag(&self) -> &'static str {
        match self {
            Self::ErrMagic => "err_magic",
            Self::ErrCrc { .. } => "err_crc",
            Self::ErrAlign(_) => "err_align",
            Self::ErrSpanOob => "err_span_oob",
            Self::ErrExtId(_) => "err_ext_id",
            Self::ErrRecordKind(_) => "err_record_kind",
            Self::ErrVersion(_) => "err_version",
            Self::ErrExtentCount(_) => "err_extent_count",
            Self::InvalidLength { .. } => "err_len",
        }
    }
}

/// All 8 canonical `SessionStore` record kinds stored inside `.slab` frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum RecordKind {
    Turn = 1,
    Event = 2,
    OpStart = 3,
    OpFinish = 4,
    Compaction = 5,
    Budget = 6,
    Handoff = 7,
    TreeMeta = 8,
}

impl RecordKind {
    pub const ALL: [Self; 8] = [
        Self::Turn,
        Self::Event,
        Self::OpStart,
        Self::OpFinish,
        Self::Compaction,
        Self::Budget,
        Self::Handoff,
        Self::TreeMeta,
    ];

    pub const fn from_u16(raw: u16) -> Result<Self, AbiError> {
        match raw {
            1 => Ok(Self::Turn),
            2 => Ok(Self::Event),
            3 => Ok(Self::OpStart),
            4 => Ok(Self::OpFinish),
            5 => Ok(Self::Compaction),
            6 => Ok(Self::Budget),
            7 => Ok(Self::Handoff),
            8 => Ok(Self::TreeMeta),
            other => Err(AbiError::ErrRecordKind(other)),
        }
    }

    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Turn => "turn",
            Self::Event => "event",
            Self::OpStart => "op_start",
            Self::OpFinish => "op_finish",
            Self::Compaction => "compaction",
            Self::Budget => "budget",
            Self::Handoff => "handoff",
            Self::TreeMeta => "tree_meta",
        }
    }
}

/// Encode [`TurnRole`] into bits `0..=2` of `TurnFrameHeaderV1::role_and_flags`.
pub const fn encode_turn_role(role: TurnRole) -> u16 {
    match role {
        TurnRole::System => 0,
        TurnRole::User => 1,
        TurnRole::Assistant => 2,
        TurnRole::Tool => 3,
    }
}

/// Decode [`TurnRole`] from bits `0..=2` of `TurnFrameHeaderV1::role_and_flags`.
pub const fn decode_turn_role(role_and_flags: u16) -> TurnRole {
    match role_and_flags & ROLE_MASK {
        0 => TurnRole::System,
        1 => TurnRole::User,
        2 => TurnRole::Assistant,
        _ => TurnRole::Tool,
    }
}

/// Relative byte span `(off, len)` within a `TurnFrame`, zero absolute pointers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct RelSpan32 {
    pub off: u32,
    pub len: u32,
}

impl RelSpan32 {
    pub const EMPTY: Self = Self { off: 0, len: 0 };

    pub const fn new(off: u32, len: u32) -> Self {
        Self { off, len }
    }

    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    pub fn check_bounds(self, min_off: u32, frame_len: u32) -> Result<(), AbiError> {
        if self.len == 0 {
            if self.off == 0 || self.off <= frame_len {
                return Ok(());
            }
            return Err(AbiError::ErrSpanOob);
        }
        if self.off < min_off {
            return Err(AbiError::ErrSpanOob);
        }
        match self.off.checked_add(self.len) {
            Some(end) if end <= frame_len => Ok(()),
            _ => Err(AbiError::ErrSpanOob),
        }
    }

    pub fn slice(self, frame: &[u8]) -> Result<&[u8], AbiError> {
        if self.len == 0 {
            return Ok(&[]);
        }
        let start = self.off as usize;
        let end = start
            .checked_add(self.len as usize)
            .ok_or(AbiError::ErrSpanOob)?;
        frame.get(start..end).ok_or(AbiError::ErrSpanOob)
    }
}

/// Semantic kind of a `16B` [`ContentAtomV1`] slice for zero-copy wire framing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum ContentAtomKind {
    /// JSON-escaped string literal bytes (including surrounding quotes) of text content.
    TextEscapedJson = 1,
    /// Pre-serialized canonical JSON `tool_use` / `function_call` block.
    ToolUseJson = 2,
    /// Pre-serialized canonical JSON `tool_result` / `function_call_output` block.
    ToolResultJson = 3,
    /// Pre-serialized opaque thinking / encrypted reasoning block.
    ThinkingJson = 4,
    /// Raw UTF-8 slice (not JSON-escaped).
    RawUtf8 = 5,
    /// Reference to a `MediaBlobStore` digest (`64B` lowercase hex).
    ImageBlobRef = 6,
}

impl ContentAtomKind {
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            1 => Some(Self::TextEscapedJson),
            2 => Some(Self::ToolUseJson),
            3 => Some(Self::ToolResultJson),
            4 => Some(Self::ThinkingJson),
            5 => Some(Self::RawUtf8),
            6 => Some(Self::ImageBlobRef),
            _ => None,
        }
    }
}

/// 16-byte Little-Endian pre-escaped content atom descriptor inside a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentAtomV1 {
    pub kind: u16,
    pub flags: u16,
    pub rel_off: u32,
    pub rel_len: u32,
    pub atom_crc32c: u32,
}

impl ContentAtomV1 {
    pub fn encode(self) -> [u8; CONTENT_ATOM_LEN] {
        let mut out = [0_u8; CONTENT_ATOM_LEN];
        out[0..2].copy_from_slice(&self.kind.to_le_bytes());
        out[2..4].copy_from_slice(&self.flags.to_le_bytes());
        out[4..8].copy_from_slice(&self.rel_off.to_le_bytes());
        out[8..12].copy_from_slice(&self.rel_len.to_le_bytes());
        out[12..16].copy_from_slice(&self.atom_crc32c.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, AbiError> {
        if bytes.len() != CONTENT_ATOM_LEN {
            return Err(AbiError::InvalidLength {
                expected: CONTENT_ATOM_LEN,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            kind: read_u16_le(bytes, 0),
            flags: read_u16_le(bytes, 2),
            rel_off: read_u32_le(bytes, 4),
            rel_len: read_u32_le(bytes, 8),
            atom_crc32c: read_u32_le(bytes, 12),
        })
    }

    pub fn span(self) -> RelSpan32 {
        RelSpan32::new(self.rel_off, self.rel_len)
    }
}

/// 64-byte immutable header at offset `0..64` of every `.slab` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlabHeaderV1 {
    pub magic: [u8; 8],
    pub abi_version: u32,
    pub page_align_log2: u32,
    pub slab_uuid: [u8; 16],
    pub parent_slab_uuid: [u8; 16],
    pub created_at_ms: u64,
    pub parent_cutoff_bytes: u32,
    pub header_crc32c: u32,
}

impl SlabHeaderV1 {
    pub fn new(
        page_align_log2: u32,
        slab_uuid: [u8; 16],
        parent_slab_uuid: [u8; 16],
        created_at_ms: u64,
        parent_cutoff_bytes: u32,
    ) -> Self {
        let mut hdr = Self {
            magic: SLAB_MAGIC,
            abi_version: SLAB_ABI_VERSION,
            page_align_log2,
            slab_uuid,
            parent_slab_uuid,
            created_at_ms,
            parent_cutoff_bytes,
            header_crc32c: 0,
        };
        let encoded = hdr.encode_without_crc();
        hdr.header_crc32c = crc32c(&encoded[0..60]);
        hdr
    }

    fn encode_without_crc(&self) -> [u8; SLAB_HEADER_LEN] {
        let mut out = [0_u8; SLAB_HEADER_LEN];
        out[0..8].copy_from_slice(&self.magic);
        out[8..12].copy_from_slice(&self.abi_version.to_le_bytes());
        out[12..16].copy_from_slice(&self.page_align_log2.to_le_bytes());
        out[16..32].copy_from_slice(&self.slab_uuid);
        out[32..48].copy_from_slice(&self.parent_slab_uuid);
        out[48..56].copy_from_slice(&self.created_at_ms.to_le_bytes());
        out[56..60].copy_from_slice(&self.parent_cutoff_bytes.to_le_bytes());
        out[60..64].copy_from_slice(&self.header_crc32c.to_le_bytes());
        out
    }

    pub fn encode(&self) -> [u8; SLAB_HEADER_LEN] {
        let mut out = self.encode_without_crc();
        let crc = crc32c(&out[0..60]);
        out[60..64].copy_from_slice(&crc.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, AbiError> {
        if bytes.len() != SLAB_HEADER_LEN {
            return Err(AbiError::InvalidLength {
                expected: SLAB_HEADER_LEN,
                actual: bytes.len(),
            });
        }
        let mut magic = [0_u8; 8];
        magic.copy_from_slice(&bytes[0..8]);
        if magic != SLAB_MAGIC {
            return Err(AbiError::ErrMagic);
        }
        let abi_version = read_u32_le(bytes, 8);
        if abi_version != SLAB_ABI_VERSION {
            return Err(AbiError::ErrVersion(abi_version));
        }
        let header_crc32c = read_u32_le(bytes, 60);
        let actual_crc = crc32c(&bytes[0..60]);
        if header_crc32c != actual_crc {
            return Err(AbiError::ErrCrc {
                expected: header_crc32c,
                actual: actual_crc,
            });
        }
        let mut slab_uuid = [0_u8; 16];
        slab_uuid.copy_from_slice(&bytes[16..32]);
        let mut parent_slab_uuid = [0_u8; 16];
        parent_slab_uuid.copy_from_slice(&bytes[32..48]);
        Ok(Self {
            magic,
            abi_version,
            page_align_log2: read_u32_le(bytes, 12),
            slab_uuid,
            parent_slab_uuid,
            created_at_ms: read_u64_le(bytes, 48),
            parent_cutoff_bytes: read_u32_le(bytes, 56),
            header_crc32c,
        })
    }
}

/// 64-byte header preceding every 64B-aligned frame in a `.slab` extent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TurnFrameHeaderV1 {
    pub frame_magic: u32,
    pub record_kind: u16,
    pub role_and_flags: u16,
    pub total_padded_bytes: u32,
    pub payload_len: u32,
    pub atom_count: u32,
    pub turn_id_span: RelSpan32,
    pub parent_turn_id_span: RelSpan32,
    pub content_utf8_span: RelSpan32,
    pub canon_meta_json_span: RelSpan32,
    pub blob_ref_count: u32,
    pub payload_crc32c: u32,
    pub header_crc32c: u32,
}

impl TurnFrameHeaderV1 {
    pub fn encode(&self) -> [u8; TURN_FRAME_HEADER_LEN] {
        let mut out = [0_u8; TURN_FRAME_HEADER_LEN];
        out[0..4].copy_from_slice(&self.frame_magic.to_le_bytes());
        out[4..6].copy_from_slice(&self.record_kind.to_le_bytes());
        out[6..8].copy_from_slice(&self.role_and_flags.to_le_bytes());
        out[8..12].copy_from_slice(&self.total_padded_bytes.to_le_bytes());
        out[12..16].copy_from_slice(&self.payload_len.to_le_bytes());
        out[16..20].copy_from_slice(&self.atom_count.to_le_bytes());
        out[20..24].copy_from_slice(&self.turn_id_span.off.to_le_bytes());
        out[24..28].copy_from_slice(&self.turn_id_span.len.to_le_bytes());
        out[28..32].copy_from_slice(&self.parent_turn_id_span.off.to_le_bytes());
        out[32..36].copy_from_slice(&self.parent_turn_id_span.len.to_le_bytes());
        out[36..40].copy_from_slice(&self.content_utf8_span.off.to_le_bytes());
        out[40..44].copy_from_slice(&self.content_utf8_span.len.to_le_bytes());
        out[44..48].copy_from_slice(&self.canon_meta_json_span.off.to_le_bytes());
        out[48..52].copy_from_slice(&self.canon_meta_json_span.len.to_le_bytes());
        out[52..56].copy_from_slice(&self.blob_ref_count.to_le_bytes());
        out[56..60].copy_from_slice(&self.payload_crc32c.to_le_bytes());
        let crc = crc32c(&out[0..60]);
        out[60..64].copy_from_slice(&crc.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, AbiError> {
        if bytes.len() != TURN_FRAME_HEADER_LEN {
            return Err(AbiError::InvalidLength {
                expected: TURN_FRAME_HEADER_LEN,
                actual: bytes.len(),
            });
        }
        let frame_magic = read_u32_le(bytes, 0);
        if frame_magic != FRAME_MAGIC {
            return Err(AbiError::ErrMagic);
        }
        let header_crc32c = read_u32_le(bytes, 60);
        let actual_crc = crc32c(&bytes[0..60]);
        if header_crc32c != actual_crc {
            return Err(AbiError::ErrCrc {
                expected: header_crc32c,
                actual: actual_crc,
            });
        }
        let record_kind = read_u16_le(bytes, 4);
        let _ = RecordKind::from_u16(record_kind)?;
        let total_padded_bytes = read_u32_le(bytes, 8);
        if total_padded_bytes < TURN_FRAME_HEADER_LEN as u32
            || !total_padded_bytes.is_multiple_of(FRAME_ALIGN as u32)
        {
            return Err(AbiError::ErrAlign(total_padded_bytes));
        }
        let payload_len = read_u32_le(bytes, 12);
        let payload_end = (TURN_FRAME_HEADER_LEN as u32)
            .checked_add(payload_len)
            .ok_or(AbiError::ErrSpanOob)?;
        if payload_end > total_padded_bytes {
            return Err(AbiError::ErrSpanOob);
        }
        let atom_count = read_u32_le(bytes, 16);
        let atoms_bytes = atom_count
            .checked_mul(CONTENT_ATOM_LEN as u32)
            .ok_or(AbiError::ErrSpanOob)?;
        let min_data_off = (TURN_FRAME_HEADER_LEN as u32)
            .checked_add(atoms_bytes)
            .ok_or(AbiError::ErrSpanOob)?;
        if min_data_off > total_padded_bytes {
            return Err(AbiError::ErrSpanOob);
        }
        let blob_ref_count = read_u32_le(bytes, 52);
        let blob_table_bytes = blob_ref_count
            .checked_mul(BLOB_REF_STRIDE as u32)
            .ok_or(AbiError::ErrSpanOob)?;
        if blob_table_bytes > payload_len {
            return Err(AbiError::ErrSpanOob);
        }

        let turn_id_span = RelSpan32::new(read_u32_le(bytes, 20), read_u32_le(bytes, 24));
        let parent_turn_id_span = RelSpan32::new(read_u32_le(bytes, 28), read_u32_le(bytes, 32));
        let content_utf8_span = RelSpan32::new(read_u32_le(bytes, 36), read_u32_le(bytes, 40));
        let canon_meta_json_span = RelSpan32::new(read_u32_le(bytes, 44), read_u32_le(bytes, 48));

        turn_id_span.check_bounds(min_data_off, total_padded_bytes)?;
        parent_turn_id_span.check_bounds(min_data_off, total_padded_bytes)?;
        content_utf8_span.check_bounds(min_data_off, total_padded_bytes)?;
        canon_meta_json_span.check_bounds(min_data_off, total_padded_bytes)?;

        Ok(Self {
            frame_magic,
            record_kind,
            role_and_flags: read_u16_le(bytes, 6),
            total_padded_bytes,
            payload_len,
            atom_count,
            turn_id_span,
            parent_turn_id_span,
            content_utf8_span,
            canon_meta_json_span,
            blob_ref_count,
            payload_crc32c: read_u32_le(bytes, 56),
            header_crc32c,
        })
    }

    pub const fn kind(&self) -> Result<RecordKind, AbiError> {
        RecordKind::from_u16(self.record_kind)
    }

    pub const fn turn_role(&self) -> TurnRole {
        decode_turn_role(self.role_and_flags)
    }

    pub const fn has_blobs(&self) -> bool {
        (self.role_and_flags & FLAG_HAS_BLOBS) != 0 || self.blob_ref_count > 0
    }

    pub const fn pre_escaped_atoms(&self) -> bool {
        (self.role_and_flags & FLAG_PRE_ESCAPED_ATOMS) != 0
    }

    pub const fn encrypted_reasoning(&self) -> bool {
        (self.role_and_flags & FLAG_ENCRYPTED_REASONING) != 0
    }
}

/// 64-byte header at offset `0..64` of every `.spine` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpineHeaderV1 {
    pub magic: [u8; 8],
    pub abi_version: u32,
    pub extent_count: u16,
    pub reserved: u16,
    pub session_id_hash128: [u8; 16],
    pub base_seq: u64,
    pub created_at_ms: u64,
    pub reserved2: [u8; 12],
    pub header_crc32c: u32,
}

impl SpineHeaderV1 {
    pub fn new(
        extent_count: u16,
        session_id_hash128: [u8; 16],
        base_seq: u64,
        created_at_ms: u64,
    ) -> Result<Self, AbiError> {
        if extent_count == 0 || usize::from(extent_count) > MAX_EXTENT_CHAIN {
            return Err(AbiError::ErrExtentCount(u32::from(extent_count)));
        }
        let mut hdr = Self {
            magic: SPINE_MAGIC,
            abi_version: SLAB_ABI_VERSION,
            extent_count,
            reserved: 0,
            session_id_hash128,
            base_seq,
            created_at_ms,
            reserved2: [0; 12],
            header_crc32c: 0,
        };
        let raw = hdr.encode();
        hdr.header_crc32c = read_u32_le(&raw, 60);
        Ok(hdr)
    }

    pub fn encode(&self) -> [u8; SPINE_HEADER_LEN] {
        let mut out = [0_u8; SPINE_HEADER_LEN];
        out[0..8].copy_from_slice(&self.magic);
        out[8..12].copy_from_slice(&self.abi_version.to_le_bytes());
        out[12..14].copy_from_slice(&self.extent_count.to_le_bytes());
        out[14..16].copy_from_slice(&self.reserved.to_le_bytes());
        out[16..32].copy_from_slice(&self.session_id_hash128);
        out[32..40].copy_from_slice(&self.base_seq.to_le_bytes());
        out[40..48].copy_from_slice(&self.created_at_ms.to_le_bytes());
        out[48..60].copy_from_slice(&self.reserved2);
        let crc = crc32c(&out[0..60]);
        out[60..64].copy_from_slice(&crc.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, AbiError> {
        if bytes.len() != SPINE_HEADER_LEN {
            return Err(AbiError::InvalidLength {
                expected: SPINE_HEADER_LEN,
                actual: bytes.len(),
            });
        }
        let mut magic = [0_u8; 8];
        magic.copy_from_slice(&bytes[0..8]);
        if magic != SPINE_MAGIC {
            return Err(AbiError::ErrMagic);
        }
        let abi_version = read_u32_le(bytes, 8);
        if abi_version != SLAB_ABI_VERSION {
            return Err(AbiError::ErrVersion(abi_version));
        }
        let header_crc32c = read_u32_le(bytes, 60);
        let actual_crc = crc32c(&bytes[0..60]);
        if header_crc32c != actual_crc {
            return Err(AbiError::ErrCrc {
                expected: header_crc32c,
                actual: actual_crc,
            });
        }
        let extent_count = read_u16_le(bytes, 12);
        if extent_count == 0 || usize::from(extent_count) > MAX_EXTENT_CHAIN {
            return Err(AbiError::ErrExtentCount(u32::from(extent_count)));
        }
        let mut session_id_hash128 = [0_u8; 16];
        session_id_hash128.copy_from_slice(&bytes[16..32]);
        let mut reserved2 = [0_u8; 12];
        reserved2.copy_from_slice(&bytes[48..60]);
        Ok(Self {
            magic,
            abi_version,
            extent_count,
            reserved: read_u16_le(bytes, 14),
            session_id_hash128,
            base_seq: read_u64_le(bytes, 32),
            created_at_ms: read_u64_le(bytes, 40),
            reserved2,
            header_crc32c,
        })
    }
}

/// Exact 32-byte zero-padding Little-Endian spine commit entry (`P0-TRAP-01`).
///
/// Bit packing of `ts_tag: u64`:
/// - `[0..48)` = `ts_ms` (48-bit Unix millisecond timestamp)
/// - `[48..52)` = `ext_id` (`0..8`)
/// - `[52..56)` = `record_kind` (`1..=8`)
/// - `[56..64)` = `flags` (`u8`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpineEntryV1 {
    pub ts_tag: u64,
    pub seq_delta: u32,
    pub node_id: u32,
    pub parent_id: u32,
    pub off: u32,
    pub len: u32,
    pub entry_crc32c: u32,
}

impl SpineEntryV1 {
    /// Pack `(ts_ms, ext_id, record_kind, flags)` into the 64-bit `ts_tag` word.
    pub const fn pack_ts_tag(ts_ms: u64, ext_id: u8, record_kind: RecordKind, flags: u8) -> u64 {
        let ts48 = ts_ms & 0x0000_FFFF_FFFF_FFFF;
        ts48 | ((ext_id as u64 & 0xF) << 48)
            | ((record_kind.as_u16() as u64 & 0xF) << 52)
            | ((flags as u64) << 56)
    }

    pub const fn ts_ms(&self) -> u64 {
        self.ts_tag & 0x0000_FFFF_FFFF_FFFF
    }

    pub const fn ext_id(&self) -> u8 {
        ((self.ts_tag >> 48) & 0xF) as u8
    }

    pub const fn record_kind_raw(&self) -> u16 {
        ((self.ts_tag >> 52) & 0xF) as u16
    }

    pub const fn record_kind(&self) -> Result<RecordKind, AbiError> {
        RecordKind::from_u16(self.record_kind_raw())
    }

    pub const fn flags(&self) -> u8 {
        ((self.ts_tag >> 56) & 0xFF) as u8
    }

    /// Construct a valid `SpineEntryV1` bound to `frame_payload_crc32c`
    /// (`entry_crc32c = crc32c(bytes[0..28]) ^ frame_payload_crc32c`).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        ts_ms: u64,
        ext_id: u8,
        record_kind: RecordKind,
        flags: u8,
        seq_delta: u32,
        node_id: u32,
        parent_id: u32,
        off: u32,
        len: u32,
        frame_payload_crc32c: u32,
    ) -> Result<Self, AbiError> {
        if usize::from(ext_id) >= MAX_EXTENT_CHAIN {
            return Err(AbiError::ErrExtId(ext_id));
        }
        if !off.is_multiple_of(FRAME_ALIGN as u32) {
            return Err(AbiError::ErrAlign(off));
        }
        if len < TURN_FRAME_HEADER_LEN as u32 || !len.is_multiple_of(FRAME_ALIGN as u32) {
            return Err(AbiError::ErrAlign(len));
        }
        let mut entry = Self {
            ts_tag: Self::pack_ts_tag(ts_ms, ext_id, record_kind, flags),
            seq_delta,
            node_id,
            parent_id,
            off,
            len,
            entry_crc32c: 0,
        };
        let raw = entry.encode_raw();
        entry.entry_crc32c = crc32c(&raw[0..28]) ^ frame_payload_crc32c;
        Ok(entry)
    }

    /// Encode exact 32-byte LE representation preserving `self.entry_crc32c`.
    pub fn encode_raw(&self) -> [u8; SPINE_ENTRY_LEN] {
        let mut out = [0_u8; SPINE_ENTRY_LEN];
        out[0..8].copy_from_slice(&self.ts_tag.to_le_bytes());
        out[8..12].copy_from_slice(&self.seq_delta.to_le_bytes());
        out[12..16].copy_from_slice(&self.node_id.to_le_bytes());
        out[16..20].copy_from_slice(&self.parent_id.to_le_bytes());
        out[20..24].copy_from_slice(&self.off.to_le_bytes());
        out[24..28].copy_from_slice(&self.len.to_le_bytes());
        out[28..32].copy_from_slice(&self.entry_crc32c.to_le_bytes());
        out
    }

    /// Decode and validate a standalone 32-byte `SpineEntryV1` (`frame_payload_crc32c == 0`).
    pub fn decode_standalone(bytes: &[u8]) -> Result<Self, AbiError> {
        Self::decode_with_frame_crc(bytes, 0)
    }

    /// Decode a 32-byte `SpineEntryV1` without frame payload CRC verification yet
    /// (validates `ext_id`, `record_kind`, and `64B` alignment; call `verify_frame_crc`
    /// once the frame header's `payload_crc32c` is read).
    pub fn decode_unchecked_crc(bytes: &[u8]) -> Result<Self, AbiError> {
        if bytes.len() != SPINE_ENTRY_LEN {
            return Err(AbiError::InvalidLength {
                expected: SPINE_ENTRY_LEN,
                actual: bytes.len(),
            });
        }
        let entry = Self {
            ts_tag: read_u64_le(bytes, 0),
            seq_delta: read_u32_le(bytes, 8),
            node_id: read_u32_le(bytes, 12),
            parent_id: read_u32_le(bytes, 16),
            off: read_u32_le(bytes, 20),
            len: read_u32_le(bytes, 24),
            entry_crc32c: read_u32_le(bytes, 28),
        };
        if usize::from(entry.ext_id()) >= MAX_EXTENT_CHAIN {
            return Err(AbiError::ErrExtId(entry.ext_id()));
        }
        let _ = entry.record_kind()?;
        if !entry.off.is_multiple_of(FRAME_ALIGN as u32) {
            return Err(AbiError::ErrAlign(entry.off));
        }
        if entry.len < TURN_FRAME_HEADER_LEN as u32 || !entry.len.is_multiple_of(FRAME_ALIGN as u32)
        {
            return Err(AbiError::ErrAlign(entry.len));
        }
        Ok(entry)
    }

    /// Verify `entry_crc32c == crc32c(bytes[0..28]) ^ frame_payload_crc32c`.
    pub fn verify_frame_crc(&self, frame_payload_crc32c: u32) -> Result<(), AbiError> {
        let raw = self.encode_raw();
        let expected = crc32c(&raw[0..28]) ^ frame_payload_crc32c;
        if self.entry_crc32c != expected {
            return Err(AbiError::ErrCrc {
                expected: self.entry_crc32c,
                actual: expected,
            });
        }
        Ok(())
    }

    /// Decode and verify against a known `frame_payload_crc32c`.
    pub fn decode_with_frame_crc(
        bytes: &[u8],
        frame_payload_crc32c: u32,
    ) -> Result<Self, AbiError> {
        let entry = Self::decode_unchecked_crc(bytes)?;
        entry.verify_frame_crc(frame_payload_crc32c)?;
        Ok(entry)
    }
}

/// Count maximal contiguous valid standalone 32B `SpineEntryV1` records from byte 0,
/// halting cleanly at any corrupt entry or `< 32B` torn tail (`SPINE-011`).
pub fn count_valid_standalone_spine_entries(bytes: &[u8]) -> usize {
    let mut count = 0_usize;
    let mut offset = 0_usize;
    while offset + SPINE_ENTRY_LEN <= bytes.len() {
        let slice = &bytes[offset..offset + SPINE_ENTRY_LEN];
        if SpineEntryV1::decode_standalone(slice).is_ok() {
            count += 1;
            offset += SPINE_ENTRY_LEN;
        } else {
            break;
        }
    }
    count
}

/// 24-byte extent descriptor slot inside [`BranchManifestV1`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ExtentDescriptorV1 {
    pub slab_uuid: [u8; 16],
    pub cutoff_bytes: u32,
    pub flags: u32,
}

impl ExtentDescriptorV1 {
    pub fn encode(&self) -> [u8; EXTENT_DESCRIPTOR_LEN] {
        let mut out = [0_u8; EXTENT_DESCRIPTOR_LEN];
        out[0..16].copy_from_slice(&self.slab_uuid);
        out[16..20].copy_from_slice(&self.cutoff_bytes.to_le_bytes());
        out[20..24].copy_from_slice(&self.flags.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, AbiError> {
        if bytes.len() != EXTENT_DESCRIPTOR_LEN {
            return Err(AbiError::InvalidLength {
                expected: EXTENT_DESCRIPTOR_LEN,
                actual: bytes.len(),
            });
        }
        let mut slab_uuid = [0_u8; 16];
        slab_uuid.copy_from_slice(&bytes[0..16]);
        Ok(Self {
            slab_uuid,
            cutoff_bytes: read_u32_le(bytes, 16),
            flags: read_u32_le(bytes, 20),
        })
    }

    pub const fn is_head(&self) -> bool {
        (self.flags & EXTENT_FLAG_HEAD) != 0
    }
}

/// 256-byte exact manifest (`<sid>/branch.manifest`) binding up to `8` extents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BranchManifestV1 {
    pub magic: [u8; 8],
    pub abi_version: u32,
    pub extent_count: u32,
    pub extents: [ExtentDescriptorV1; MAX_EXTENT_CHAIN],
    pub reserved: [u8; 44],
    pub manifest_crc32c: u32,
}

impl BranchManifestV1 {
    pub fn new(extents_slice: &[ExtentDescriptorV1]) -> Result<Self, AbiError> {
        if extents_slice.is_empty() || extents_slice.len() > MAX_EXTENT_CHAIN {
            return Err(AbiError::ErrExtentCount(extents_slice.len() as u32));
        }
        let mut extents = [ExtentDescriptorV1::default(); MAX_EXTENT_CHAIN];
        extents[..extents_slice.len()].copy_from_slice(extents_slice);
        let mut manifest = Self {
            magic: BRANCH_MAGIC,
            abi_version: SLAB_ABI_VERSION,
            extent_count: extents_slice.len() as u32,
            extents,
            reserved: [0; 44],
            manifest_crc32c: 0,
        };
        let encoded = manifest.encode();
        manifest.manifest_crc32c = read_u32_le(&encoded, 252);
        Ok(manifest)
    }

    pub fn active_extents(&self) -> &[ExtentDescriptorV1] {
        let count = (self.extent_count as usize).min(MAX_EXTENT_CHAIN);
        &self.extents[..count]
    }

    pub fn encode(&self) -> [u8; BRANCH_MANIFEST_LEN] {
        let mut out = [0_u8; BRANCH_MANIFEST_LEN];
        out[0..8].copy_from_slice(&self.magic);
        out[8..12].copy_from_slice(&self.abi_version.to_le_bytes());
        out[12..16].copy_from_slice(&self.extent_count.to_le_bytes());
        for (idx, desc) in self.extents.iter().enumerate() {
            let start = 16 + idx * EXTENT_DESCRIPTOR_LEN;
            out[start..start + EXTENT_DESCRIPTOR_LEN].copy_from_slice(&desc.encode());
        }
        out[208..252].copy_from_slice(&self.reserved);
        let crc = crc32c(&out[0..252]);
        out[252..256].copy_from_slice(&crc.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, AbiError> {
        if bytes.len() != BRANCH_MANIFEST_LEN {
            return Err(AbiError::InvalidLength {
                expected: BRANCH_MANIFEST_LEN,
                actual: bytes.len(),
            });
        }
        let mut magic = [0_u8; 8];
        magic.copy_from_slice(&bytes[0..8]);
        if magic != BRANCH_MAGIC {
            return Err(AbiError::ErrMagic);
        }
        let abi_version = read_u32_le(bytes, 8);
        if abi_version != SLAB_ABI_VERSION {
            return Err(AbiError::ErrVersion(abi_version));
        }
        let manifest_crc32c = read_u32_le(bytes, 252);
        let actual_crc = crc32c(&bytes[0..252]);
        if manifest_crc32c != actual_crc {
            return Err(AbiError::ErrCrc {
                expected: manifest_crc32c,
                actual: actual_crc,
            });
        }
        let extent_count = read_u32_le(bytes, 12);
        if extent_count == 0 || extent_count as usize > MAX_EXTENT_CHAIN {
            return Err(AbiError::ErrExtentCount(extent_count));
        }
        let mut extents = [ExtentDescriptorV1::default(); MAX_EXTENT_CHAIN];
        for (idx, slot) in extents.iter_mut().enumerate() {
            let start = 16 + idx * EXTENT_DESCRIPTOR_LEN;
            *slot = ExtentDescriptorV1::decode(&bytes[start..start + EXTENT_DESCRIPTOR_LEN])?;
        }
        let mut reserved = [0_u8; 44];
        reserved.copy_from_slice(&bytes[208..252]);
        Ok(Self {
            magic,
            abi_version,
            extent_count,
            extents,
            reserved,
            manifest_crc32c,
        })
    }
}

/// Format a 16-byte slab UUID as 32 lowercase hex characters.
pub fn format_uuid_hex(uuid: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &b in uuid {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Parse a 32-char lowercase/uppercase hex string into a 16-byte UUID.
pub fn parse_uuid_hex(hex: &str) -> Option<[u8; 16]> {
    if hex.len() != 32 {
        return None;
    }
    let mut out = [0_u8; 16];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

#[inline]
fn read_u16_le(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

#[inline]
fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

#[inline]
fn read_u64_le(bytes: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        bytes[off],
        bytes[off + 1],
        bytes[off + 2],
        bytes[off + 3],
        bytes[off + 4],
        bytes[off + 5],
        bytes[off + 6],
        bytes[off + 7],
    ])
}

/// Canonical `SlabABI v1` numeric status codes shared identically with
/// `raisin/stdlib/extent.rsn` and `raisin_slab_kernel.o`.
pub const FFI_SLAB_OK: u64 = 0;
pub const FFI_SLAB_ERR_LEN: u64 = 1;
pub const FFI_SLAB_ERR_MAGIC: u64 = 2;
pub const FFI_SLAB_ERR_CRC: u64 = 4;
pub const FFI_SLAB_ERR_ALIGN: u64 = 5;
pub const FFI_SLAB_ERR_SPAN_OOB: u64 = 6;
pub const FFI_SLAB_ERR_EXT_ID: u64 = 7;
pub const FFI_SLAB_ERR_RECORD_KIND: u64 = 8;

/// Pure-Rust reference matching `raisin_slab_verify_frame` byte-for-byte.
pub fn verify_frame_abi_code(slab: &[u8], off: u32, len: u32) -> u64 {
    let (off, len) = (off as usize, len as usize);
    if len < TURN_FRAME_HEADER_LEN
        || slab.len() < TURN_FRAME_HEADER_LEN
        || off > slab.len() - TURN_FRAME_HEADER_LEN
        || len > slab.len() - off
    {
        return FFI_SLAB_ERR_LEN;
    }
    let h = &slab[off..off + TURN_FRAME_HEADER_LEN];
    if read_u32_le(h, 0) != FRAME_MAGIC {
        return FFI_SLAB_ERR_MAGIC;
    }
    if !(1..=8).contains(&read_u16_le(h, 4)) {
        return FFI_SLAB_ERR_RECORD_KIND;
    }
    let total = read_u32_le(h, 8) as usize;
    if total < TURN_FRAME_HEADER_LEN || (total & 63) != 0 {
        return FFI_SLAB_ERR_ALIGN;
    }
    if read_u32_le(h, 60) != crc32c_update(0, &h[..60]) {
        return FFI_SLAB_ERR_CRC;
    }
    let plen = read_u32_le(h, 12) as usize;
    let acnt = read_u32_le(h, 16) as usize;
    if plen > total - TURN_FRAME_HEADER_LEN
        || acnt > 65536
        || acnt.saturating_mul(CONTENT_ATOM_LEN) > total - TURN_FRAME_HEADER_LEN
    {
        return FFI_SLAB_ERR_SPAN_OOB;
    }
    let ok_span = |o: u32, l: u32| (o as usize) <= total && (l as usize) <= total - (o as usize);
    if !ok_span(read_u32_le(h, 20), read_u32_le(h, 24))
        || !ok_span(read_u32_le(h, 28), read_u32_le(h, 32))
        || !ok_span(read_u32_le(h, 36), read_u32_le(h, 40))
        || !ok_span(read_u32_le(h, 44), read_u32_le(h, 48))
    {
        return FFI_SLAB_ERR_SPAN_OOB;
    }
    if len > TURN_FRAME_HEADER_LEN {
        if len < total {
            return FFI_SLAB_ERR_LEN;
        }
        let payload_start = off + TURN_FRAME_HEADER_LEN;
        if read_u32_le(h, 56) != crc32c_update(0, &slab[payload_start..payload_start + plen]) {
            return FFI_SLAB_ERR_CRC;
        }
        for i in 0..acnt {
            let aoff = payload_start + i * CONTENT_ATOM_LEN;
            if aoff + CONTENT_ATOM_LEN > slab.len() {
                return FFI_SLAB_ERR_SPAN_OOB;
            }
            if !ok_span(read_u32_le(slab, aoff + 4), read_u32_le(slab, aoff + 8)) {
                return FFI_SLAB_ERR_SPAN_OOB;
            }
        }
    }
    FFI_SLAB_OK
}

/// Pure-Rust reference matching `raisin_slab_scan_spine` byte-for-byte.
pub fn scan_spine_abi_count(spine: &[u8], ext_sizes: &[u64]) -> u64 {
    let mut pos = 0usize;
    if spine.len() >= SPINE_HEADER_LEN && spine[..8] == SPINE_MAGIC {
        if SpineHeaderV1::decode(&spine[..SPINE_HEADER_LEN]).is_err() {
            return 0;
        }
        pos = SPINE_HEADER_LEN;
    }
    let mut count = 0u64;
    while spine.len().saturating_sub(pos) >= SPINE_ENTRY_LEN {
        let e = &spine[pos..pos + SPINE_ENTRY_LEN];
        if read_u32_le(e, 28) != crc32c_update(0, &e[..28]) {
            break;
        }
        let tag = read_u64_le(e, 0);
        let ext_id = ((tag >> 48) & 0xF) as usize;
        let rk = ((tag >> 52) & 0xF) as u8;
        let fo = read_u32_le(e, 20) as u64;
        let fl = read_u32_le(e, 24) as u64;
        if ext_id >= MAX_EXTENT_CHAIN || !(1..=8).contains(&rk) || (fo & 63) != 0 || (fl & 63) != 0
        {
            break;
        }
        if !ext_sizes.is_empty()
            && (ext_id >= ext_sizes.len() || fo > ext_sizes[ext_id] || fl > ext_sizes[ext_id] - fo)
        {
            break;
        }
        count += 1;
        pos += SPINE_ENTRY_LEN;
    }
    count
}

/// Pure-Rust reference matching `raisin_slab_scatter_plan` byte-for-byte.
pub fn scatter_plan_abi(frame: &[u8], cache_ctrl_mask: u32, out_spans: &mut [u64]) -> u64 {
    if verify_frame_abi_code(frame, 0, frame.len() as u32) != FFI_SLAB_OK {
        return u64::MAX;
    }
    let acnt = read_u32_le(frame, 16) as usize;
    if acnt > 0 && frame.len() > TURN_FRAME_HEADER_LEN {
        let mut n = 0usize;
        for i in 0..acnt {
            let aoff = TURN_FRAME_HEADER_LEN + i * CONTENT_ATOM_LEN;
            if n >= out_spans.len() || aoff + CONTENT_ATOM_LEN > frame.len() {
                break;
            }
            let flags = read_u16_le(frame, aoff + 2) as u32;
            let ro = read_u32_le(frame, aoff + 4) as u64;
            let rl = read_u32_le(frame, aoff + 8) as u64;
            if (cache_ctrl_mask == 0 || (flags & cache_ctrl_mask) != 0) && rl > 0 {
                out_spans[n] = (ro << 32) | rl;
                n += 1;
            }
        }
        return n as u64;
    }
    let ro = read_u32_le(frame, 36) as u64;
    let rl = read_u32_le(frame, 40) as u64;
    if rl > 0 && !out_spans.is_empty() {
        out_spans[0] = (ro << 32) | rl;
        1
    } else {
        0
    }
}
