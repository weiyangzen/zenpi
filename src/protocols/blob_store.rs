//! Content-addressed spill-to-disk blob store and streaming base64/hash adapters.
//!
//! Tier-3 memory offload for zenpi:
//! - Small media (`<= 256 KiB` individually, `<= 4 MiB` per-session cache) stays inline in RAM.
//! - Larger multimodal attachments, tool-returned images, and `> 64 KiB` peer-session mail
//!   payloads spill atomically to `0600` content-addressed files under `<zenpi_home>/blobs/<xx>/<sha>.blob`.
//! - HTTP uploads splice spilled blobs directly from disk through a `64 KiB` streaming base64
//!   reader (`BlobSplicingReader`), eliminating the 5-6x RAM amplification of full-body base64 strings.
#![forbid(unsafe_code)]

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Objects strictly larger than 256 KiB automatically spill to `MediaBlobStore`.
pub const INLINE_MEDIA_THRESHOLD_BYTES: usize = 256 * 1024;
/// Maximum cumulative in-RAM media cache per active session before forcing disk spill.
pub const MAX_SESSION_MEDIA_RAM_BYTES: usize = 4 * 1024 * 1024;
/// Inline payload threshold for peer-session mailbox frames; larger payloads spill by `BlobRef`.
pub const MAX_MAILBOX_INLINE_SPILL_BYTES: usize = 64 * 1024;
/// Default aggregate blob-store capacity ceiling (1 GiB).
pub const DEFAULT_MAX_BLOB_STORE_BYTES: u64 = 1024 * 1024 * 1024;
/// Default unreferenced blob retention window (7 days).
pub const DEFAULT_BLOB_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Raw chunk size for streaming base64 encoding — exact multiple of 3 bytes so no
/// intermediate `=` padding is emitted before EOF.
const STREAM_RAW_CHUNK: usize = 48 * 1024;
const SHA256_HEX_LEN: usize = 64;

/// Compact (~160 B) content-addressed pointer carried in RAM, session journals,
/// and peer-session mailbox envelopes instead of raw bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlobRef {
    pub sha256: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Garbage-collection receipt for [`MediaBlobStore::gc`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlobGcReport {
    pub scanned: usize,
    pub removed: usize,
    pub reclaimed_bytes: u64,
    pub retained_bytes: u64,
}

/// Content-addressed `0600` disk store for spilled multimodal & inter-session blobs.
#[derive(Debug, Clone)]
pub struct MediaBlobStore {
    root: PathBuf,
}

impl MediaBlobStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn default_store() -> Self {
        Self::new(default_blob_root())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Return the validated sharded path `<root>/<sha[..2]>/<sha>.blob`.
    pub fn blob_path(&self, sha256: &str) -> io::Result<PathBuf> {
        validate_sha256_hex(sha256)?;
        Ok(self.root.join(&sha256[..2]).join(format!("{sha256}.blob")))
    }

    /// Persist `bytes` atomically (`0600`, symlink-refused) and return its [`BlobRef`].
    pub fn put_bytes(&self, bytes: &[u8], mime_type: Option<&str>) -> io::Result<BlobRef> {
        let mut cursor = io::Cursor::new(bytes);
        self.put_reader(&mut cursor, bytes.len() as u64, mime_type)
    }

    /// Stream from `reader` in `64 KiB` chunks directly into an atomic `0600` temp
    /// file while computing SHA-256 — never buffers the full payload in RAM.
    pub fn put_reader<R: Read>(
        &self,
        reader: &mut R,
        max_bytes: u64,
        mime_type: Option<&str>,
    ) -> io::Result<BlobRef> {
        ensure_private_dir(&self.root)?;
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let tmp_name = format!(
            ".blob-tmp-{}-{}.part",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let tmp_path = self.root.join(tmp_name);
        reject_symlink(&tmp_path)?;

        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = opts.open(&tmp_path)?;
        let write_res = (|| -> io::Result<(String, u64)> {
            let mut hasher = Sha256::new();
            let mut buf = [0_u8; 64 * 1024];
            let mut total = 0_u64;
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                total = total.saturating_add(n as u64);
                if total > max_bytes {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("blob exceeds {max_bytes} byte limit"),
                    ));
                }
                hasher.update(&buf[..n]);
                file.write_all(&buf[..n])?;
            }
            file.flush()?;
            file.sync_data()?;
            Ok((format!("{:x}", hasher.finalize()), total))
        })();

        let (sha256, size_bytes) = match write_res {
            Ok(pair) => pair,
            Err(err) => {
                drop(file);
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        };
        drop(file);

        let dest = self.blob_path(&sha256)?;
        if let Some(shard) = dest.parent() {
            ensure_private_dir(shard)?;
        }
        if let Ok(meta) = fs::symlink_metadata(&dest) {
            if meta.file_type().is_symlink() || !meta.is_file() {
                let _ = fs::remove_file(&tmp_path);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "refusing non-regular or symlink blob target",
                ));
            }
            if meta.len() == size_bytes {
                let _ = fs::remove_file(&tmp_path);
                return Ok(BlobRef {
                    sha256,
                    size_bytes,
                    mime_type: mime_type.map(str::to_owned),
                });
            }
        }
        if let Err(err) = fs::rename(&tmp_path, &dest) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(BlobRef {
            sha256,
            size_bytes,
            mime_type: mime_type.map(str::to_owned),
        })
    }

    /// Open a verified regular `0600` blob file without following symlinks.
    pub fn open_blob(&self, sha256: &str) -> io::Result<File> {
        let path = self.blob_path(sha256)?;
        reject_symlink(&path)?;
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        let file = opts.open(&path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "blob path is not a regular file",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.mode() & 0o077 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "blob file has insecure permissions",
                ));
            }
        }
        Ok(file)
    }

    /// Bounded read for tests, inspection, or small fallback encoding.
    pub fn read_blob_bounded(&self, sha256: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
        let file = self.open_blob(sha256)?;
        let len = file.metadata()?.len();
        if len > max_bytes as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("blob exceeds {max_bytes} byte read bound"),
            ));
        }
        let mut out = Vec::with_capacity(len as usize);
        file.take((max_bytes as u64).saturating_add(1))
            .read_to_end(&mut out)?;
        if out.len() > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("blob exceeds {max_bytes} byte read bound"),
            ));
        }
        Ok(out)
    }

    /// Deterministic reference-safe GC: never removes digests in `referenced_sha256s`;
    /// deletes unreferenced blobs older than `ttl_ms`, then evicts oldest unreferenced
    /// blobs until total size fits `max_total_bytes`.
    pub fn gc(
        &self,
        referenced_sha256s: &BTreeSet<String>,
        now_ms: u64,
        ttl_ms: u64,
        max_total_bytes: u64,
    ) -> io::Result<BlobGcReport> {
        let mut report = BlobGcReport::default();
        if !self.root.exists() {
            return Ok(report);
        }
        let mut unreferenced: Vec<(u64, u64, PathBuf)> = Vec::new();
        let mut total_bytes = 0_u64;

        for shard_entry in fs::read_dir(&self.root)? {
            let shard_path = shard_entry?.path();
            let shard_meta = fs::symlink_metadata(&shard_path)?;
            if shard_meta.file_type().is_symlink() || !shard_meta.is_dir() {
                continue;
            }
            for blob_entry in fs::read_dir(&shard_path)? {
                let blob_path = blob_entry?.path();
                let meta = fs::symlink_metadata(&blob_path)?;
                if meta.file_type().is_symlink() || !meta.is_file() {
                    continue;
                }
                let Some(stem) = blob_path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Some(sha) = stem.strip_suffix(".blob") else {
                    continue;
                };
                if validate_sha256_hex(sha).is_err() {
                    continue;
                }
                report.scanned += 1;
                let size = meta.len();
                let modified_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
                    .unwrap_or(0);
                if referenced_sha256s.contains(sha) {
                    total_bytes = total_bytes.saturating_add(size);
                } else if now_ms.saturating_sub(modified_ms) >= ttl_ms {
                    if fs::remove_file(&blob_path).is_ok() {
                        report.removed += 1;
                        report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(size);
                    }
                } else {
                    total_bytes = total_bytes.saturating_add(size);
                    unreferenced.push((modified_ms, size, blob_path));
                }
            }
        }

        if total_bytes > max_total_bytes {
            // Evict oldest unreferenced blobs first.
            unreferenced.sort_by_key(|(mtime, _, _)| *mtime);
            for (_, size, path) in unreferenced {
                if total_bytes <= max_total_bytes {
                    break;
                }
                if fs::remove_file(&path).is_ok() {
                    total_bytes = total_bytes.saturating_sub(size);
                    report.removed += 1;
                    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(size);
                }
            }
        }
        report.retained_bytes = total_bytes;
        Ok(report)
    }

    /// Reference-safe GC wired to `.slab` `HAS_BLOBS` ref scanning (`ZPP-015`).
    ///
    /// Scans every directory/file in `slab_roots` via `PROT_READ` `slab::collect_slab_blob_refs`,
    /// unions all referenced SHA-256 digests with `referenced_sha256s`, and runs [`Self::gc`].
    pub fn gc_with_slab_roots(
        &self,
        referenced_sha256s: &BTreeSet<String>,
        slab_roots: &[&Path],
        now_ms: u64,
        ttl_ms: u64,
        max_total_bytes: u64,
    ) -> io::Result<BlobGcReport> {
        let mut merged = referenced_sha256s.clone();
        for root in slab_roots {
            if let Ok(slab_refs) = crate::slab::collect_slab_blob_refs(root) {
                merged.extend(slab_refs);
            }
        }
        self.gc(&merged, now_ms, ttl_ms, max_total_bytes)
    }
}

pub fn default_blob_root() -> PathBuf {
    if let Ok(dir) = std::env::var("ZENPI_BLOB_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Ok(zenpi_home) = std::env::var("ZENPI_HOME")
        && !zenpi_home.trim().is_empty()
    {
        return PathBuf::from(zenpi_home).join("blobs");
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".zenpi").join("blobs")
}

pub fn validate_sha256_hex(sha256: &str) -> io::Result<()> {
    if sha256.len() != SHA256_HEX_LEN
        || !sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid lowercase sha256 blob digest",
        ));
    }
    Ok(())
}

fn reject_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing symlink blob path",
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "blob directory is not a regular directory",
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

/// Zero-copy streaming `Sha256` `io::Write` sink (eliminates `serde_json::to_vec` copies).
#[derive(Default)]
pub struct HashWriter {
    hasher: Sha256,
}

impl HashWriter {
    pub fn new() -> Self {
        Self {
            hasher: Sha256::new(),
        }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.hasher.update(bytes);
    }

    pub fn finalize_hex(self) -> String {
        format!("{:x}", self.hasher.finalize())
    }
}

impl Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.hasher.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Zero-allocation serialized-byte counter (`io::Write` sink).
#[derive(Default)]
pub struct ByteCountWriter {
    pub len: usize,
}

impl ByteCountWriter {
    pub const fn new() -> Self {
        Self { len: 0 }
    }

    pub const fn bytes(&self) -> usize {
        self.len
    }
}

impl Write for ByteCountWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.len = self.len.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Streaming `io::Read` that base64-encodes a blob file in `48 KiB -> 64 KiB` chunks.
pub struct Base64BlobReader {
    file: File,
    prefix: Vec<u8>,
    prefix_pos: usize,
    raw_buf: Vec<u8>,
    encoded: Vec<u8>,
    encoded_pos: usize,
    eof: bool,
}

impl Base64BlobReader {
    pub fn new(file: File, prefix: Option<&str>) -> Self {
        Self {
            file,
            prefix: prefix.map(|p| p.as_bytes().to_vec()).unwrap_or_default(),
            prefix_pos: 0,
            raw_buf: vec![0_u8; STREAM_RAW_CHUNK],
            encoded: Vec::with_capacity((STREAM_RAW_CHUNK / 3) * 4 + 4),
            encoded_pos: 0,
            eof: false,
        }
    }
}

impl Read for Base64BlobReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.prefix_pos < self.prefix.len() {
            let n = (self.prefix.len() - self.prefix_pos).min(out.len());
            out[..n].copy_from_slice(&self.prefix[self.prefix_pos..self.prefix_pos + n]);
            self.prefix_pos += n;
            return Ok(n);
        }
        if self.encoded_pos < self.encoded.len() {
            let n = (self.encoded.len() - self.encoded_pos).min(out.len());
            out[..n].copy_from_slice(&self.encoded[self.encoded_pos..self.encoded_pos + n]);
            self.encoded_pos += n;
            return Ok(n);
        }
        if self.eof {
            return Ok(0);
        }
        // Fill raw_buf up to STREAM_RAW_CHUNK (a multiple of 3 bytes) unless EOF.
        let mut filled = 0_usize;
        while filled < self.raw_buf.len() {
            let n = self.file.read(&mut self.raw_buf[filled..])?;
            if n == 0 {
                self.eof = true;
                break;
            }
            filled += n;
        }
        if filled == 0 {
            return Ok(0);
        }
        self.encoded.clear();
        let encoded_str = BASE64_STANDARD.encode(&self.raw_buf[..filled]);
        self.encoded.extend_from_slice(encoded_str.as_bytes());
        self.encoded_pos = 0;
        let n = self.encoded.len().min(out.len());
        out[..n].copy_from_slice(&self.encoded[..n]);
        self.encoded_pos = n;
        Ok(n)
    }
}

/// One registered spilled-blob splice target bound to a per-request nonce.
#[derive(Debug, Clone)]
pub struct BlobSpliceEntry {
    pub sha256: String,
    pub data_url_prefix: Option<String>,
}

/// Per-request nonce-scoped sentinel table for zero-amplification streaming upload.
#[derive(Debug)]
pub struct BlobSpliceTable {
    nonce: u64,
    entries: HashMap<String, BlobSpliceEntry>,
}

impl BlobSpliceTable {
    pub fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        Self {
            nonce: ts ^ seq.rotate_left(17) ^ u64::from(std::process::id()).rotate_left(33),
            entries: HashMap::new(),
        }
    }

    pub fn register_data_url(&mut self, mime_type: &str, sha256: &str) -> String {
        let token = format!("__zenpi_blob_{:016x}_url_{sha256}__", self.nonce);
        self.entries.insert(
            token.clone(),
            BlobSpliceEntry {
                sha256: sha256.to_owned(),
                data_url_prefix: Some(format!("data:{mime_type};base64,")),
            },
        );
        token
    }

    pub fn register_raw_base64(&mut self, sha256: &str) -> String {
        let token = format!("__zenpi_blob_{:016x}_raw_{sha256}__", self.nonce);
        self.entries.insert(
            token.clone(),
            BlobSpliceEntry {
                sha256: sha256.to_owned(),
                data_url_prefix: None,
            },
        );
        token
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl Default for BlobSpliceTable {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    static ACTIVE_SPLICE: RefCell<Option<BlobSpliceTable>> = const { RefCell::new(None) };
}

/// Run `body` with an active nonce-scoped [`BlobSpliceTable`] so protocol encoders
/// emit tiny sentinels instead of loading spilled blobs into RAM.
pub fn with_blob_splice_context<T>(body: impl FnOnce() -> T) -> (T, BlobSpliceTable) {
    let previous = ACTIVE_SPLICE.with(|cell| cell.borrow_mut().replace(BlobSpliceTable::new()));
    struct Guard(Option<BlobSpliceTable>);
    impl Drop for Guard {
        fn drop(&mut self) {
            let prev = self.0.take();
            ACTIVE_SPLICE.with(|cell| *cell.borrow_mut() = prev);
        }
    }
    let mut guard = Guard(previous);
    let result = body();
    let table = ACTIVE_SPLICE
        .with(|cell| cell.borrow_mut().take())
        .unwrap_or_default();
    let prev = guard.0.take();
    ACTIVE_SPLICE.with(|cell| *cell.borrow_mut() = prev);
    (result, table)
}

/// If a [`with_blob_splice_context`] is active, register a `data:<mime>;base64,...`
/// sentinel and return it without touching disk.
pub fn try_register_data_url_sentinel(mime_type: &str, sha256: &str) -> Option<String> {
    ACTIVE_SPLICE.with(|cell| {
        cell.borrow_mut()
            .as_mut()
            .map(|table| table.register_data_url(mime_type, sha256))
    })
}

/// If a [`with_blob_splice_context`] is active, register a raw-base64 sentinel.
pub fn try_register_raw_base64_sentinel(sha256: &str) -> Option<String> {
    ACTIVE_SPLICE.with(|cell| {
        cell.borrow_mut()
            .as_mut()
            .map(|table| table.register_raw_base64(sha256))
    })
}

enum SpliceSegment {
    Literal(Vec<u8>),
    Blob(BlobSpliceEntry),
}

/// Streaming JSON `io::Read` that splices verified `BlobSpliceTable` sentinels
/// directly from [`MediaBlobStore`] in `64 KiB` chunks with O(64 KiB) peak RAM.
pub struct BlobSplicingReader {
    store: MediaBlobStore,
    segments: std::vec::IntoIter<SpliceSegment>,
    active_literal: Option<(Vec<u8>, usize)>,
    active_blob: Option<Base64BlobReader>,
}

impl BlobSplicingReader {
    pub fn new(json_bytes: Vec<u8>, table: &BlobSpliceTable, store: MediaBlobStore) -> Self {
        let mut segments = Vec::new();
        if table.entries.is_empty() {
            segments.push(SpliceSegment::Literal(json_bytes));
        } else {
            // Locate every exact nonce-scoped token occurrence in order.
            let mut matches: Vec<(usize, usize, BlobSpliceEntry)> = Vec::new();
            for (token, entry) in &table.entries {
                let needle = token.as_bytes();
                let mut start = 0;
                while let Some(pos) = find_subslice(&json_bytes[start..], needle) {
                    let abs = start + pos;
                    matches.push((abs, abs + needle.len(), entry.clone()));
                    start = abs + needle.len();
                }
            }
            matches.sort_by_key(|(start, _, _)| *start);
            let mut cursor = 0;
            for (start, end, entry) in matches {
                if start < cursor {
                    continue;
                }
                if start > cursor {
                    segments.push(SpliceSegment::Literal(json_bytes[cursor..start].to_vec()));
                }
                segments.push(SpliceSegment::Blob(entry));
                cursor = end;
            }
            if cursor < json_bytes.len() {
                segments.push(SpliceSegment::Literal(json_bytes[cursor..].to_vec()));
            }
        }
        Self {
            store,
            segments: segments.into_iter(),
            active_literal: None,
            active_blob: None,
        }
    }
}

impl Read for BlobSplicingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if let Some((bytes, pos)) = &mut self.active_literal {
                if *pos < bytes.len() {
                    let n = (bytes.len() - *pos).min(buf.len());
                    buf[..n].copy_from_slice(&bytes[*pos..*pos + n]);
                    *pos += n;
                    return Ok(n);
                }
                self.active_literal = None;
            }
            if let Some(blob_reader) = &mut self.active_blob {
                let n = blob_reader.read(buf)?;
                if n > 0 {
                    return Ok(n);
                }
                self.active_blob = None;
            }
            match self.segments.next() {
                Some(SpliceSegment::Literal(bytes)) => {
                    self.active_literal = Some((bytes, 0));
                }
                Some(SpliceSegment::Blob(entry)) => {
                    let file = self.store.open_blob(&entry.sha256)?;
                    self.active_blob = Some(Base64BlobReader::new(
                        file,
                        entry.data_url_prefix.as_deref(),
                    ));
                }
                None => return Ok(0),
            }
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
