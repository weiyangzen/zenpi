//! Append-only `session.spine` reader/writer, torn-tail recovery, and node index.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use sha2::{Digest, Sha256};

use super::abi::{
    AbiError, MAX_EXTENT_CHAIN, SPINE_ENTRY_LEN, SPINE_HEADER_LEN, SpineEntryV1, SpineHeaderV1,
};

/// Safe positional write-all advancing `st_size` atomically before spine commit.
pub fn pwrite_all(file: &File, mut offset: u64, mut data: &[u8]) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        while !data.is_empty() {
            match file.write_at(data, offset) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "short pwrite")),
                Ok(n) => {
                    offset = offset.saturating_add(n as u64);
                    data = &data[n..];
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut clone = file.try_clone()?;
        clone.seek(SeekFrom::Start(offset))?;
        clone.write_all(data)
    }
}

/// Compute the canonical 128-bit `session_id_hash128` stored in [`SpineHeaderV1`].
pub fn session_id_hash128(session_id: &str) -> [u8; 16] {
    let digest = Sha256::digest(session_id.as_bytes());
    let mut out = [0_u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// Read and validate the 64-byte [`SpineHeaderV1`] and recover the maximal contiguous
/// prefix of structurally valid 32-byte [`SpineEntryV1`] records from `bytes`.
///
/// `verify_entry` receives each candidate [`SpineEntryV1`] so callers can cross-check
/// `off + len <= extent_len` and `entry_crc32c == crc32c(bytes[0..28]) ^ frame.payload_crc32c`
/// before admitting the entry. Recovery halts cleanly at the first corrupt or `< 32B` torn tail.
pub fn recover_spine_bytes<F>(
    bytes: &[u8],
    mut verify_entry: F,
) -> Result<(SpineHeaderV1, Vec<SpineEntryV1>, usize), AbiError>
where
    F: FnMut(&SpineEntryV1) -> bool,
{
    if bytes.len() < SPINE_HEADER_LEN {
        return Err(AbiError::InvalidLength {
            expected: SPINE_HEADER_LEN,
            actual: bytes.len(),
        });
    }
    let header = SpineHeaderV1::decode(&bytes[..SPINE_HEADER_LEN])?;
    let body = &bytes[SPINE_HEADER_LEN..];
    let mut entries = Vec::with_capacity(body.len() / SPINE_ENTRY_LEN);
    let mut cursor = 0_usize;
    while cursor + SPINE_ENTRY_LEN <= body.len() {
        let slice = &body[cursor..cursor + SPINE_ENTRY_LEN];
        match SpineEntryV1::decode_unchecked_crc(slice) {
            Ok(entry) if usize::from(entry.ext_id()) < usize::from(header.extent_count) => {
                if verify_entry(&entry) {
                    entries.push(entry);
                    cursor += SPINE_ENTRY_LEN;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    let torn_tail_bytes = body.len().saturating_sub(cursor);
    Ok((header, entries, torn_tail_bytes))
}

/// Create a fresh `0600` `session.spine` file containing its `64B` [`SpineHeaderV1`].
pub fn create_spine_file(path: &Path, header: &SpineHeaderV1) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let file = opts.open(path)?;
    let encoded = header.encode();
    pwrite_all(&file, 0, &encoded)?;
    Ok(file)
}

/// Open an existing `session.spine` file read-write without following symlinks.
pub fn open_spine_rw(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW);
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "spine path is not a regular file",
        ));
    }
    Ok(file)
}

/// Read all bytes of `session.spine` without following symlinks.
pub fn read_spine_file_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW);
    let mut file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "spine path is not a regular file",
        ));
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    Ok(buf)
}

/// Write a single `32B` [`SpineEntryV1`] commit record at slot `entry_index`.
pub fn write_spine_entry(file: &File, entry_index: usize, entry: &SpineEntryV1) -> io::Result<()> {
    let offset = (SPINE_HEADER_LEN + entry_index * SPINE_ENTRY_LEN) as u64;
    let encoded = entry.encode_raw();
    pwrite_all(file, offset, &encoded)
}

/// Update `extent_count` in the 64-byte [`SpineHeaderV1`] (never shrinks file).
pub fn write_spine_header(file: &File, header: &SpineHeaderV1) -> io::Result<()> {
    let encoded = header.encode();
    pwrite_all(file, 0, &encoded)
}

/// Compact in-memory index over `SpineEntryV1` slots enabling O(1) lookup by
/// `node_id` and tree ancestry reconstruction without materializing `Turn`s.
#[derive(Debug, Clone, Default)]
pub struct SpineIndex {
    entries: Vec<SpineEntryV1>,
    by_node_id: BTreeMap<u32, usize>,
}

impl SpineIndex {
    pub fn from_entries(entries: Vec<SpineEntryV1>) -> Self {
        let mut by_node_id = BTreeMap::new();
        for (idx, e) in entries.iter().enumerate() {
            by_node_id.insert(e.node_id, idx);
        }
        Self {
            entries,
            by_node_id,
        }
    }

    pub fn push(&mut self, entry: SpineEntryV1) {
        let idx = self.entries.len();
        self.by_node_id.insert(entry.node_id, idx);
        self.entries.push(entry);
    }

    pub fn entries(&self) -> &[SpineEntryV1] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get_by_node_id(&self, node_id: u32) -> Option<&SpineEntryV1> {
        self.by_node_id
            .get(&node_id)
            .and_then(|&idx| self.entries.get(idx))
    }

    /// Walk `parent_id` links from `leaf_node_id` back to the root (`u32::MAX`),
    /// returning indices in root-to-leaf order (cycle-safe).
    pub fn ancestry_indices(&self, leaf_node_id: u32) -> Vec<usize> {
        let mut chain = Vec::new();
        let mut cur = leaf_node_id;
        let max_steps = self.entries.len();
        for _ in 0..max_steps {
            let Some(&idx) = self.by_node_id.get(&cur) else {
                break;
            };
            chain.push(idx);
            let parent = self.entries[idx].parent_id;
            if parent == u32::MAX || parent == cur {
                break;
            }
            cur = parent;
        }
        chain.reverse();
        chain
    }

    /// Verify every entry's `ext_id` is within `0..extent_count`.
    pub fn max_ext_id(&self) -> Option<u8> {
        self.entries.iter().map(SpineEntryV1::ext_id).max()
    }

    pub fn validate_extent_count(&self, extent_count: usize) -> bool {
        extent_count > 0
            && extent_count <= MAX_EXTENT_CHAIN
            && self
                .entries
                .iter()
                .all(|e| usize::from(e.ext_id()) < extent_count)
    }
}
