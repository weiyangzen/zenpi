//! Pure `#![forbid(unsafe_code)]` `CatalogROSlab v1` binary ABI for lazy
//! `~/.zenpi/catalog.roslab` (`0600`, `O_NOFOLLOW`, `PROT_READ | MAP_SHARED`).
//!
//! Static built-in `ModelRegistry` and prompt literals remain in binary `.rodata`
//! (`0` idle `VmRSS` regression on `G-LOAD(2000)` `<= 5.50 MiB`); `catalog.roslab`
//! stores ONLY dynamic user `config.toml` profiles, `skills/` index, and
//! pre-extracted provider SPKI SHA-256 pins shared directly with `raisin-pi`.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::slab::abi::{AbiError, RelSpan32, align_up_64, crc32c};

/// 8-byte magic for `~/.zenpi/catalog.roslab`.
pub const ROSLAB_MAGIC: [u8; 8] = *b"ZPROSL01";
/// Frozen ABI version for `CatalogROSlab v1`.
pub const ROSLAB_ABI_VERSION: u32 = 1;
/// Exact 64-byte header size.
pub const ROSLAB_HEADER_LEN: usize = 64;
/// Exact 96-byte fixed SPKI pin record (`64B` NUL-padded ASCII hostname + `32B` SHA-256).
pub const SPKI_PIN_RECORD_LEN: usize = 96;
/// Maximum SPKI host length in bytes.
pub const SPKI_HOST_MAX_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RoslabAbiError {
    #[error("roslab ABI error: {0}")]
    Abi(#[from] AbiError),
    #[error("invalid SPKI pin host `{0}`")]
    InvalidHost(String),
    #[error("invalid UTF-8 in catalog roslab")]
    InvalidUtf8,
    #[error("SPKI pin table length mismatch")]
    InvalidPinTable,
}

/// Pre-extracted provider TLS SPKI SHA-256 pin shared between `zenpi` and `raisin-pi`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpkiPinEntryV1 {
    pub host: String,
    pub spki_sha256: [u8; 32],
}

impl SpkiPinEntryV1 {
    pub fn new(host: impl Into<String>, spki_sha256: [u8; 32]) -> Result<Self, RoslabAbiError> {
        let host = host.into();
        if host.is_empty()
            || host.len() > SPKI_HOST_MAX_LEN
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
        {
            return Err(RoslabAbiError::InvalidHost(host));
        }
        Ok(Self { host, spki_sha256 })
    }

    pub fn encode(&self) -> Result<[u8; SPKI_PIN_RECORD_LEN], RoslabAbiError> {
        if self.host.is_empty() || self.host.len() > SPKI_HOST_MAX_LEN {
            return Err(RoslabAbiError::InvalidHost(self.host.clone()));
        }
        let mut out = [0_u8; SPKI_PIN_RECORD_LEN];
        out[..self.host.len()].copy_from_slice(self.host.as_bytes());
        out[64..96].copy_from_slice(&self.spki_sha256);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, RoslabAbiError> {
        if bytes.len() != SPKI_PIN_RECORD_LEN {
            return Err(AbiError::InvalidLength {
                expected: SPKI_PIN_RECORD_LEN,
                actual: bytes.len(),
            }
            .into());
        }
        let host_raw = &bytes[..SPKI_HOST_MAX_LEN];
        let end = host_raw
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(SPKI_HOST_MAX_LEN);
        let host = std::str::from_utf8(&host_raw[..end])
            .map_err(|_| RoslabAbiError::InvalidUtf8)?
            .to_owned();
        let mut spki_sha256 = [0_u8; 32];
        spki_sha256.copy_from_slice(&bytes[64..96]);
        Self::new(host, spki_sha256)
    }
}

/// 64-byte zero-padding Little-Endian header for `CatalogROSlab v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogRoslabHeaderV1 {
    pub magic: [u8; 8],
    pub abi_version: u32,
    pub flags: u32,
    pub created_at_ms: u64,
    pub profiles_json_span: RelSpan32,
    pub skills_json_span: RelSpan32,
    pub spki_pins_span: RelSpan32,
    pub spki_pin_count: u32,
    pub payload_len: u32,
    pub payload_crc32c: u32,
    pub header_crc32c: u32,
}

impl CatalogRoslabHeaderV1 {
    pub fn encode(&self) -> [u8; ROSLAB_HEADER_LEN] {
        let mut out = [0_u8; ROSLAB_HEADER_LEN];
        out[0..8].copy_from_slice(&self.magic);
        out[8..12].copy_from_slice(&self.abi_version.to_le_bytes());
        out[12..16].copy_from_slice(&self.flags.to_le_bytes());
        out[16..24].copy_from_slice(&self.created_at_ms.to_le_bytes());
        out[24..28].copy_from_slice(&self.profiles_json_span.off.to_le_bytes());
        out[28..32].copy_from_slice(&self.profiles_json_span.len.to_le_bytes());
        out[32..36].copy_from_slice(&self.skills_json_span.off.to_le_bytes());
        out[36..40].copy_from_slice(&self.skills_json_span.len.to_le_bytes());
        out[40..44].copy_from_slice(&self.spki_pins_span.off.to_le_bytes());
        out[44..48].copy_from_slice(&self.spki_pins_span.len.to_le_bytes());
        out[48..52].copy_from_slice(&self.spki_pin_count.to_le_bytes());
        out[52..56].copy_from_slice(&self.payload_len.to_le_bytes());
        out[56..60].copy_from_slice(&self.payload_crc32c.to_le_bytes());
        let crc = crc32c(&out[0..60]);
        out[60..64].copy_from_slice(&crc.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, RoslabAbiError> {
        if bytes.len() != ROSLAB_HEADER_LEN {
            return Err(AbiError::InvalidLength {
                expected: ROSLAB_HEADER_LEN,
                actual: bytes.len(),
            }
            .into());
        }
        let mut magic = [0_u8; 8];
        magic.copy_from_slice(&bytes[0..8]);
        if magic != ROSLAB_MAGIC {
            return Err(AbiError::ErrMagic.into());
        }
        let abi_version = u32_le(bytes, 8);
        if abi_version != ROSLAB_ABI_VERSION {
            return Err(AbiError::ErrVersion(abi_version).into());
        }
        let header_crc32c = u32_le(bytes, 60);
        let actual_crc = crc32c(&bytes[0..60]);
        if header_crc32c != actual_crc {
            return Err(AbiError::ErrCrc {
                expected: header_crc32c,
                actual: actual_crc,
            }
            .into());
        }
        let payload_len = u32_le(bytes, 52);
        let total = (ROSLAB_HEADER_LEN as u32)
            .checked_add(payload_len)
            .ok_or(AbiError::ErrSpanOob)?;
        let profiles_json_span = RelSpan32::new(u32_le(bytes, 24), u32_le(bytes, 28));
        let skills_json_span = RelSpan32::new(u32_le(bytes, 32), u32_le(bytes, 36));
        let spki_pins_span = RelSpan32::new(u32_le(bytes, 40), u32_le(bytes, 44));
        let spki_pin_count = u32_le(bytes, 48);

        profiles_json_span.check_bounds(ROSLAB_HEADER_LEN as u32, total)?;
        skills_json_span.check_bounds(ROSLAB_HEADER_LEN as u32, total)?;
        spki_pins_span.check_bounds(ROSLAB_HEADER_LEN as u32, total)?;
        if spki_pin_count.checked_mul(SPKI_PIN_RECORD_LEN as u32) != Some(spki_pins_span.len) {
            return Err(RoslabAbiError::InvalidPinTable);
        }

        Ok(Self {
            magic,
            abi_version,
            flags: u32_le(bytes, 12),
            created_at_ms: u64_le(bytes, 16),
            profiles_json_span,
            skills_json_span,
            spki_pins_span,
            spki_pin_count,
            payload_len,
            payload_crc32c: u32_le(bytes, 56),
            header_crc32c,
        })
    }
}

/// Encode a complete `64B`-aligned `CatalogROSlab v1` binary image.
pub fn encode_catalog_roslab(
    created_at_ms: u64,
    profiles_json: &[u8],
    skills_json: &[u8],
    spki_pins: &[SpkiPinEntryV1],
) -> Result<Vec<u8>, RoslabAbiError> {
    let mut cursor = ROSLAB_HEADER_LEN;
    let profiles_span = if profiles_json.is_empty() {
        RelSpan32::EMPTY
    } else {
        let sp = RelSpan32::new(cursor as u32, profiles_json.len() as u32);
        cursor += profiles_json.len();
        sp
    };
    let skills_span = if skills_json.is_empty() {
        RelSpan32::EMPTY
    } else {
        let sp = RelSpan32::new(cursor as u32, skills_json.len() as u32);
        cursor += skills_json.len();
        sp
    };
    let pins_bytes_len = spki_pins.len() * SPKI_PIN_RECORD_LEN;
    let pins_span = if pins_bytes_len == 0 {
        RelSpan32::EMPTY
    } else {
        let sp = RelSpan32::new(cursor as u32, pins_bytes_len as u32);
        cursor += pins_bytes_len;
        sp
    };

    let payload_len = cursor - ROSLAB_HEADER_LEN;
    let total_len = align_up_64(cursor);
    let mut buf = vec![0_u8; total_len];
    if !profiles_span.is_empty() {
        let s = profiles_span.off as usize;
        buf[s..s + profiles_json.len()].copy_from_slice(profiles_json);
    }
    if !skills_span.is_empty() {
        let s = skills_span.off as usize;
        buf[s..s + skills_json.len()].copy_from_slice(skills_json);
    }
    if !pins_span.is_empty() {
        let base = pins_span.off as usize;
        for (idx, pin) in spki_pins.iter().enumerate() {
            let rec = pin.encode()?;
            let s = base + idx * SPKI_PIN_RECORD_LEN;
            buf[s..s + SPKI_PIN_RECORD_LEN].copy_from_slice(&rec);
        }
    }
    let payload_crc32c = crc32c(&buf[ROSLAB_HEADER_LEN..ROSLAB_HEADER_LEN + payload_len]);
    let hdr = CatalogRoslabHeaderV1 {
        magic: ROSLAB_MAGIC,
        abi_version: ROSLAB_ABI_VERSION,
        flags: 0,
        created_at_ms,
        profiles_json_span: profiles_span,
        skills_json_span: skills_span,
        spki_pins_span: pins_span,
        spki_pin_count: spki_pins.len() as u32,
        payload_len: payload_len as u32,
        payload_crc32c,
        header_crc32c: 0,
    };
    buf[..ROSLAB_HEADER_LEN].copy_from_slice(&hdr.encode());
    Ok(buf)
}

/// Zero-copy verified view over a `PROT_READ` `CatalogROSlab v1` buffer.
#[derive(Debug, Clone, Copy)]
pub struct CatalogRoslabView<'a> {
    pub header: CatalogRoslabHeaderV1,
    bytes: &'a [u8],
}

impl<'a> CatalogRoslabView<'a> {
    pub fn parse_and_verify(bytes: &'a [u8]) -> Result<Self, RoslabAbiError> {
        if bytes.len() < ROSLAB_HEADER_LEN {
            return Err(AbiError::InvalidLength {
                expected: ROSLAB_HEADER_LEN,
                actual: bytes.len(),
            }
            .into());
        }
        let header = CatalogRoslabHeaderV1::decode(&bytes[..ROSLAB_HEADER_LEN])?;
        let payload_end = ROSLAB_HEADER_LEN + header.payload_len as usize;
        if bytes.len() < payload_end {
            return Err(AbiError::InvalidLength {
                expected: payload_end,
                actual: bytes.len(),
            }
            .into());
        }
        let actual_crc = crc32c(&bytes[ROSLAB_HEADER_LEN..payload_end]);
        if actual_crc != header.payload_crc32c {
            return Err(AbiError::ErrCrc {
                expected: header.payload_crc32c,
                actual: actual_crc,
            }
            .into());
        }
        // Validate UTF-8 on JSON sections.
        let _ = std::str::from_utf8(header.profiles_json_span.slice(bytes)?)
            .map_err(|_| RoslabAbiError::InvalidUtf8)?;
        let _ = std::str::from_utf8(header.skills_json_span.slice(bytes)?)
            .map_err(|_| RoslabAbiError::InvalidUtf8)?;
        Ok(Self { header, bytes })
    }

    pub fn profiles_json(&self) -> &'a str {
        let slice = self
            .header
            .profiles_json_span
            .slice(self.bytes)
            .expect("validated span");
        std::str::from_utf8(slice).expect("validated utf8")
    }

    pub fn skills_json(&self) -> &'a str {
        let slice = self
            .header
            .skills_json_span
            .slice(self.bytes)
            .expect("validated span");
        std::str::from_utf8(slice).expect("validated utf8")
    }

    pub fn spki_pins(&self) -> Result<Vec<SpkiPinEntryV1>, RoslabAbiError> {
        let table = self.header.spki_pins_span.slice(self.bytes)?;
        let count = self.header.spki_pin_count as usize;
        let mut out = Vec::with_capacity(count);
        for idx in 0..count {
            let start = idx * SPKI_PIN_RECORD_LEN;
            out.push(SpkiPinEntryV1::decode(
                &table[start..start + SPKI_PIN_RECORD_LEN],
            )?);
        }
        Ok(out)
    }

    /// Constant-time check whether `(host, presented_sha256)` matches a pinned entry.
    pub fn verify_spki_pin(&self, host: &str, presented_sha256: &[u8; 32]) -> bool {
        let Ok(pins) = self.spki_pins() else {
            return false;
        };
        let target = host.trim().to_ascii_lowercase();
        pins.iter().any(|pin| {
            pin.host.eq_ignore_ascii_case(&target) && ct_eq_32(&pin.spki_sha256, presented_sha256)
        })
    }
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0_u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

#[inline]
fn u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

#[inline]
fn u64_le(bytes: &[u8], off: usize) -> u64 {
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
