//! Zero-FD, zero-idle-heap Pi-v3 compatible usage-only ledger and native
//! streaming aggregator (`ZPP-024`), backed by Raisin Wave-25's Lean-4-certified
//! `raisin_usage_*` kernel when `--features raisin-slab` is active and an
//! identical pure-Rust implementation otherwise (`0`-byte diff parity).
//!
//! Guarantees:
//! - Strictly `#![forbid(unsafe_code)]`.
//! - `size_of::<UsageLedger>() <= 16` bytes inline on `Agent`, `+0 B` idle heap,
//!   `+0` persistent file descriptors (`G-LOAD(2000)` untouched).
//! - Path: `$ZENPI_HOME/usage/sessions/YYYY-MM-DD/<sanitized_session_id>.jsonl`
//!   with `0600` + `O_NOFOLLOW` on Unix (one file per session -> zero contention
//!   under 80-way concurrency).
//! - Zero prompts, zero replies, zero tool arguments, zero secrets; `"cwd"`
//!   records only the sanitized project directory basename (never a full host path).
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use serde::{Deserialize, Serialize};

use crate::backend::Usage;
use crate::slab::usage_ffi;

pub const USAGE_DIR_NAME: &str = "usage";
pub const USAGE_SESSIONS_DIR_NAME: &str = "sessions";
pub const USAGE_LEDGER_ENV: &str = "ZENPI_USAGE_LEDGER";
pub const STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// Ledger mode configured via `config.toml` (`usage_ledger`), `ZENPI_USAGE_LEDGER`,
/// or `--no-usage-ledger`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageLedgerMode {
    #[default]
    PiV3,
    Off,
}

impl UsageLedgerMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pi_v3" | "piv3" | "on" | "true" | "1" => Some(Self::PiV3),
            "off" | "none" | "false" | "0" | "disabled" => Some(Self::Off),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PiV3 => "pi_v3",
            Self::Off => "off",
        }
    }
}

/// Compact stateless ledger handle embedded inline inside `Agent`.
///
/// Layout on 64-bit targets: `Option<Box<PathBuf>>` (8 B, niche-optimized,
/// `None` at idle -> `0 B` heap) + `u32` sequence (4 B) + `UsageLedgerMode` (1 B)
/// = `16 B` total. Zero persistent file descriptors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLedger {
    custom_root: Option<Box<PathBuf>>,
    next_seq: u32,
    mode: UsageLedgerMode,
}

const _: () = assert!(std::mem::size_of::<UsageLedger>() <= 16);

impl Default for UsageLedger {
    fn default() -> Self {
        Self::from_env_and_config(None, false)
    }
}

impl UsageLedger {
    /// Resolve mode with strict precedence:
    /// `--no-usage-ledger` > `ZENPI_USAGE_LEDGER` > `config.toml` > default `PiV3`.
    pub fn from_env_and_config(config_mode: Option<&str>, cli_disabled: bool) -> Self {
        let mode = if cli_disabled {
            UsageLedgerMode::Off
        } else if let Ok(env_val) = env::var(USAGE_LEDGER_ENV) {
            UsageLedgerMode::parse(&env_val).unwrap_or(UsageLedgerMode::PiV3)
        } else if let Some(cfg_val) = config_mode {
            UsageLedgerMode::parse(cfg_val).unwrap_or(UsageLedgerMode::PiV3)
        } else {
            UsageLedgerMode::PiV3
        };
        Self {
            custom_root: None,
            next_seq: 1,
            mode,
        }
    }

    pub fn disabled() -> Self {
        Self {
            custom_root: None,
            next_seq: 1,
            mode: UsageLedgerMode::Off,
        }
    }

    pub fn with_root(root: PathBuf, mode: UsageLedgerMode) -> Self {
        Self {
            custom_root: Some(Box::new(root)),
            next_seq: 1,
            mode,
        }
    }

    pub const fn mode(&self) -> UsageLedgerMode {
        self.mode
    }

    pub const fn is_enabled(&self) -> bool {
        matches!(self.mode, UsageLedgerMode::PiV3)
    }

    pub fn set_mode(&mut self, mode: UsageLedgerMode) {
        self.mode = mode;
    }

    pub fn set_root(&mut self, root: PathBuf) {
        self.custom_root = Some(Box::new(root));
    }

    /// Resolve `<zenpi_home>/usage` lazily (only invoked when writing a real
    /// non-zero usage completion, never during idle `Agent` construction).
    pub fn resolve_usage_root(&self) -> Option<PathBuf> {
        if let Some(root) = &self.custom_root {
            return Some((**root).clone());
        }
        default_usage_root()
    }

    /// Best-effort zero-FD append of one completed LLM turn to
    /// `<usage_root>/sessions/YYYY-MM-DD/<sanitized_session_id>.jsonl`.
    /// Never fails or interrupts the caller's turn; returns `true` if written.
    pub fn record_turn(&mut self, record: &UsageTurnRecord<'_>) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let Some(usage_root) = self.resolve_usage_root() else {
            return false;
        };
        let seq = u64::from(self.next_seq.max(1));
        match append_turn_to_root(&usage_root, seq, record) {
            Ok(true) => {
                self.next_seq = self.next_seq.saturating_add(1);
                true
            }
            _ => false,
        }
    }
}

/// Borrowed metadata for one completed LLM call recorded to the usage ledger.
/// Contains strictly numeric usage counters and sanitized routing labels —
/// never prompts, replies, tool arguments, or credentials.
#[derive(Debug, Clone, Copy)]
pub struct UsageTurnRecord<'a> {
    pub session_id: &'a str,
    pub cwd: &'a Path,
    pub provider: &'a str,
    pub model: &'a str,
    pub started_ms: u64,
    pub completed_ms: u64,
    pub usage: Usage,
}

/// Normalized Pi-v3 token accounting (`out6`) guaranteed to satisfy
/// `input + cache_read + cache_write <= raw_input` (when `raw_input >= cache_read + cache_write`)
/// and `output == output_non_reasoning + reasoning`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedUsage {
    pub input_non_cached: u64,
    pub output_total: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
    pub output_non_reasoning: u64,
}

impl NormalizedUsage {
    pub const fn total_tokens(self) -> u64 {
        self.input_non_cached
            .saturating_add(self.output_total)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }
}

/// Normalize a `zenpi::backend::Usage` via the active kernel (Raisin FFI or pure Rust).
/// Returns `None` when all token counters are zero.
pub fn normalize_usage(usage: Usage) -> Option<NormalizedUsage> {
    let raw5 = [
        usage.input_tokens,
        usage.output_tokens,
        usage.cache_read_tokens,
        usage.cache_write_tokens,
        usage.reasoning_tokens,
    ];
    let mut out6 = [0u64; 6];
    if usage_ffi::normalize(&raw5, &mut out6) == 0 {
        return None;
    }
    Some(NormalizedUsage {
        input_non_cached: out6[0],
        output_total: out6[1],
        cache_read: out6[2],
        cache_write: out6[3],
        reasoning: out6[4],
        output_non_reasoning: out6[5],
    })
}

/// Resolve default `$ZENPI_HOME/usage` (or `$HOME/.zenpi/usage`).
pub fn default_usage_root() -> Option<PathBuf> {
    if let Some(zenpi_home) = env::var_os("ZENPI_HOME")
        && !zenpi_home.is_empty()
    {
        return Some(PathBuf::from(zenpi_home).join(USAGE_DIR_NAME));
    }
    #[cfg(windows)]
    let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = env::var_os("HOME");
    home.filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".zenpi").join(USAGE_DIR_NAME))
}

/// Sanitize a session identifier into a safe single filename component
/// (alphanumeric + `-` `_` `.`, no leading dots, capped to 128 ASCII bytes).
pub fn sanitize_session_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(128));
    for b in raw.bytes() {
        if out.len() >= 128 {
            break;
        }
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' {
            out.push(b as char);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_start_matches('.');
    if trimmed.is_empty() {
        "session".to_owned()
    } else if trimmed.len() == out.len() {
        out
    } else {
        trimmed.to_owned()
    }
}

/// Sanitize a workspace path to its basename only (`projectFromCwd` parity
/// with zero full host filesystem path disclosure).
pub fn sanitize_project_basename(cwd: &Path) -> String {
    let raw = cwd
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .unwrap_or("workspace");
    let mut out = String::with_capacity(raw.len().min(96));
    for ch in raw.chars() {
        if out.len() >= 96 {
            break;
        }
        if ch.is_control() || ch == '/' || ch == '\\' {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "workspace".to_owned()
    } else {
        out
    }
}

/// Convert Unix epoch milliseconds to `(year, month, day, hour, minute, second, millis)` in UTC
/// using Howard Hinnant's civil-from-days algorithm (zero dependencies).
fn utc_parts_from_ms(unix_ms: u64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let total_secs = unix_ms / 1_000;
    let millis = (unix_ms % 1_000) as u32;
    let secs_of_day = (total_secs % 86_400) as u32;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let z = (total_secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = y + i64::from(month <= 2);
    (year, month, day, hour, minute, second, millis)
}

pub fn unix_ms_to_utc_date(unix_ms: u64) -> String {
    let (y, m, d, _, _, _, _) = utc_parts_from_ms(unix_ms);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn unix_ms_to_iso8601(unix_ms: u64) -> String {
    let (y, m, d, hh, mm, ss, ms) = utc_parts_from_ms(unix_ms);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{ms:03}Z")
}

/// Pack a `UsageTurnRecord` into the Raisin/Rust dual binary request layout
/// (`req[0..128]` = 16 LE `u64`s, `req[128..]` = UTF-8 `str_blob`).
#[allow(clippy::too_many_arguments)]
pub fn pack_turn_request(
    include_header: bool,
    seq: u64,
    sid: &str,
    cwd_basename: &str,
    provider: &str,
    model: &str,
    started_ms: u64,
    completed_ms: u64,
    started_iso: &str,
    completed_iso: &str,
    usage: Usage,
    dst: &mut [u8],
) -> Option<usize> {
    let strings = [
        sid.as_bytes(),
        cwd_basename.as_bytes(),
        provider.as_bytes(),
        model.as_bytes(),
        started_iso.as_bytes(),
        completed_iso.as_bytes(),
    ];
    let blob_len: usize = strings.iter().map(|s| s.len()).sum();
    let total_len = 128usize.checked_add(blob_len)?;
    if total_len > dst.len() {
        return None;
    }
    let mut meta = [0u64; 16];
    meta[0] = u64::from(include_header);
    meta[1] = seq.max(1);
    meta[2] = started_ms;
    meta[3] = completed_ms;
    meta[4] = usage.input_tokens;
    meta[5] = usage.output_tokens;
    meta[6] = usage.cache_read_tokens;
    meta[7] = usage.cache_write_tokens;
    meta[8] = usage.reasoning_tokens;
    let mut off = 0u64;
    for (idx, bytes) in strings.iter().enumerate() {
        let len = u64::try_from(bytes.len()).ok()?;
        if off > u64::from(u32::MAX) || len > u64::from(u32::MAX) {
            return None;
        }
        meta[9 + idx] = (off << 32) | len;
        let start = 128 + off as usize;
        dst[start..start + bytes.len()].copy_from_slice(bytes);
        off += len;
    }
    for (i, word) in meta.iter().enumerate() {
        dst[i * 8..(i + 1) * 8].copy_from_slice(&word.to_le_bytes());
    }
    Some(total_len)
}

/// Encode Pi-v3 JSONL turn bytes via the active kernel (Raisin native FFI or pure Rust).
pub fn encode_turn_bytes(
    include_header: bool,
    seq: u64,
    record: &UsageTurnRecord<'_>,
    out_buf: &mut [u8],
) -> usize {
    let sid = sanitize_session_id(record.session_id);
    let cwd = sanitize_project_basename(record.cwd);
    let started_ms = record.started_ms;
    let completed_ms = record.completed_ms.max(started_ms);
    let started_iso = unix_ms_to_iso8601(started_ms);
    let completed_iso = unix_ms_to_iso8601(completed_ms);
    let provider = if record.provider.trim().is_empty() {
        "unknown"
    } else {
        record.provider.trim()
    };
    let model = if record.model.trim().is_empty() {
        "unknown"
    } else {
        record.model.trim()
    };
    let mut req_stack = [0u8; 4096];
    if let Some(req_len) = pack_turn_request(
        include_header,
        seq,
        &sid,
        &cwd,
        provider,
        model,
        started_ms,
        completed_ms,
        &started_iso,
        &completed_iso,
        record.usage,
        &mut req_stack,
    ) {
        return usage_ffi::encode_turn(&req_stack[..req_len], out_buf);
    }
    let needed = 128
        + sid.len()
        + cwd.len()
        + provider.len()
        + model.len()
        + started_iso.len()
        + completed_iso.len();
    let mut req_heap = vec![0u8; needed];
    match pack_turn_request(
        include_header,
        seq,
        &sid,
        &cwd,
        provider,
        model,
        started_ms,
        completed_ms,
        &started_iso,
        &completed_iso,
        record.usage,
        &mut req_heap,
    ) {
        Some(req_len) => usage_ffi::encode_turn(&req_heap[..req_len], out_buf),
        None => 0,
    }
}

fn ensure_dir_0700(dir: &Path) -> io::Result<()> {
    if dir.exists() {
        if fs::symlink_metadata(dir)?.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage ledger directory is a symlink",
            ));
        }
        return Ok(());
    }
    #[cfg(unix)]
    {
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

/// Stateless zero-FD append into `<usage_root>/sessions/YYYY-MM-DD/<sid>.jsonl`.
pub fn append_turn_to_root(
    usage_root: &Path,
    seq: u64,
    record: &UsageTurnRecord<'_>,
) -> io::Result<bool> {
    if normalize_usage(record.usage).is_none() {
        return Ok(false);
    }
    let completed_ms = record.completed_ms.max(record.started_ms);
    let date_dir_name = unix_ms_to_utc_date(completed_ms);
    let date_dir = usage_root.join(USAGE_SESSIONS_DIR_NAME).join(date_dir_name);
    ensure_dir_0700(&date_dir)?;
    let filename = format!("{}.jsonl", sanitize_session_id(record.session_id));
    let file_path = date_dir.join(filename);

    let mut create_opts = OpenOptions::new();
    create_opts.write(true).create_new(true);
    #[cfg(unix)]
    create_opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);

    let mut out_stack = [0u8; 4096];
    match create_opts.open(&file_path) {
        Ok(mut file) => {
            let n = encode_turn_bytes(true, seq, record, &mut out_stack);
            if n == 0 {
                let mut big = vec![0u8; 16 * 1024];
                let m = encode_turn_bytes(true, seq, record, &mut big);
                if m == 0 {
                    return Ok(false);
                }
                file.write_all(&big[..m])?;
            } else {
                file.write_all(&out_stack[..n])?;
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let mut append_opts = OpenOptions::new();
            append_opts.append(true);
            #[cfg(unix)]
            append_opts.custom_flags(libc::O_NOFOLLOW);
            let mut file = append_opts.open(&file_path)?;
            let n = encode_turn_bytes(false, seq, record, &mut out_stack);
            if n == 0 {
                let mut big = vec![0u8; 16 * 1024];
                let m = encode_turn_bytes(false, seq, record, &mut big);
                if m == 0 {
                    return Ok(false);
                }
                file.write_all(&big[..m])?;
            } else {
                file.write_all(&out_stack[..n])?;
            }
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

/// Fast-path raw scanner delegating to the active kernel (Raisin FFI or pure Rust).
/// Returns `[turns, input_non_cached, cache_read, cache_write, output_non_reasoning, reasoning]`.
pub fn scan_jsonl_totals(buf: &[u8]) -> [u64; 6] {
    let mut totals = [0u64; 6];
    usage_ffi::scan_jsonl(buf, &mut totals);
    totals
}

// ---------------------------------------------------------------------------
// Pure-Rust exact mirror of `raisin/stdlib/usage_ledger.rsn` (0-byte parity)
// ---------------------------------------------------------------------------

pub fn normalize_rust(raw5: &[u64; 5], out6: &mut [u64; 6]) -> u64 {
    let in_nc = raw5[0].saturating_sub(raw5[2]).saturating_sub(raw5[3]);
    let out_tot = raw5[1].max(raw5[4]);
    let out_vis = out_tot.saturating_sub(raw5[4]);
    out6[0] = in_nc;
    out6[1] = out_tot;
    out6[2] = raw5[2];
    out6[3] = raw5[3];
    out6[4] = raw5[4];
    out6[5] = out_vis;
    let total = in_nc
        .wrapping_add(out_tot)
        .wrapping_add(raw5[2])
        .wrapping_add(raw5[3]);
    u64::from(total != 0)
}

#[inline]
fn push_bytes(out: &mut [u8], pos: Option<usize>, src: &[u8]) -> Option<usize> {
    let p = pos?;
    let end = p.checked_add(src.len())?;
    if end > out.len() {
        return None;
    }
    out[p..end].copy_from_slice(src);
    Some(end)
}

#[inline]
fn push_u64(out: &mut [u8], pos: Option<usize>, mut val: u64) -> Option<usize> {
    let p = pos?;
    if val == 0 {
        return push_bytes(out, Some(p), b"0");
    }
    let mut digits = [0u8; 24];
    let mut n = 0usize;
    while val > 0 && n < digits.len() {
        digits[n] = b'0' + (val % 10) as u8;
        val /= 10;
        n += 1;
    }
    let end = p.checked_add(n)?;
    if end > out.len() {
        return None;
    }
    for i in 0..n {
        out[p + i] = digits[n - 1 - i];
    }
    Some(end)
}

#[inline]
fn hex_nibble(n: u8) -> u8 {
    if n < 10 { b'0' + n } else { b'a' + (n - 10) }
}

fn push_json_escaped(
    out: &mut [u8],
    mut pos: Option<usize>,
    blob: &[u8],
    off: usize,
    len: usize,
) -> Option<usize> {
    let slice = blob.get(off..off.checked_add(len)?)?;
    for &c in slice {
        pos = match c {
            b'"' => push_bytes(out, pos, b"\\\""),
            b'\\' => push_bytes(out, pos, b"\\\\"),
            b'\n' => push_bytes(out, pos, b"\\n"),
            b'\r' => push_bytes(out, pos, b"\\r"),
            b'\t' => push_bytes(out, pos, b"\\t"),
            0..=31 => {
                let esc = [
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    hex_nibble((c >> 4) & 0x0f),
                    hex_nibble(c & 0x0f),
                ];
                push_bytes(out, pos, &esc)
            }
            _ => push_bytes(out, pos, &[c]),
        };
        pos?;
    }
    pos
}

#[inline]
fn load_u64_le(buf: &[u8], off: usize) -> u64 {
    buf.get(off..off + 8)
        .and_then(|s| <[u8; 8]>::try_from(s).ok())
        .map(u64::from_le_bytes)
        .unwrap_or(0)
}

pub fn encode_turn_rust(req: &[u8], out_buf: &mut [u8]) -> usize {
    if req.len() < 128 {
        return 0;
    }
    let flags = load_u64_le(req, 0);
    let seq = load_u64_le(req, 8).max(1);
    let started_ms = load_u64_le(req, 16);
    let completed_ms = load_u64_le(req, 24);
    let raw_in = load_u64_le(req, 32);
    let raw_out = load_u64_le(req, 40);
    let cache_r = load_u64_le(req, 48);
    let cache_w = load_u64_le(req, 56);
    let reas = load_u64_le(req, 64);

    let in_nc = raw_in.saturating_sub(cache_r).saturating_sub(cache_w);
    let out_tot = raw_out.max(reas);
    let total_tok = in_nc
        .wrapping_add(out_tot)
        .wrapping_add(cache_r)
        .wrapping_add(cache_w);
    if total_tok == 0 {
        return 0;
    }

    let blob = &req[128..];
    let unpack = |off: usize| -> (usize, usize) {
        let w = load_u64_le(req, off);
        ((w >> 32) as usize, (w & 0xFFFF_FFFF) as usize)
    };
    let (sid_off, sid_len) = unpack(72);
    let (cwd_off, cwd_len) = unpack(80);
    let (prov_off, prov_len) = unpack(88);
    let (model_off, model_len) = unpack(96);
    let (siso_off, siso_len) = unpack(104);
    let (ciso_off, ciso_len) = unpack(112);

    let mut p = Some(0usize);
    if (flags & 1) != 0 {
        p = push_bytes(out_buf, p, br#"{"type":"session","version":3,"id":""#);
        p = push_json_escaped(out_buf, p, blob, sid_off, sid_len);
        p = push_bytes(out_buf, p, br#"","timestamp":""#);
        p = push_json_escaped(out_buf, p, blob, siso_off, siso_len);
        p = push_bytes(out_buf, p, br#"","cwd":""#);
        p = push_json_escaped(out_buf, p, blob, cwd_off, cwd_len);
        p = push_bytes(out_buf, p, b"\"}\n");
    }

    p = push_bytes(out_buf, p, br#"{"type":"message","id":"u-"#);
    p = push_u64(out_buf, p, seq);
    if seq <= 1 {
        p = push_bytes(out_buf, p, br#"","parentId":null,"timestamp":""#);
    } else {
        p = push_bytes(out_buf, p, br#"","parentId":"a-"#);
        p = push_u64(out_buf, p, seq - 1);
        p = push_bytes(out_buf, p, br#"","timestamp":""#);
    }
    p = push_json_escaped(out_buf, p, blob, siso_off, siso_len);
    p = push_bytes(out_buf, p, br#"","message":{"role":"user","timestamp":"#);
    p = push_u64(out_buf, p, started_ms);
    p = push_bytes(out_buf, p, b"}}\n");

    p = push_bytes(out_buf, p, br#"{"type":"message","id":"a-"#);
    p = push_u64(out_buf, p, seq);
    p = push_bytes(out_buf, p, br#"","parentId":"u-"#);
    p = push_u64(out_buf, p, seq);
    p = push_bytes(out_buf, p, br#"","timestamp":""#);
    p = push_json_escaped(out_buf, p, blob, ciso_off, ciso_len);
    p = push_bytes(
        out_buf,
        p,
        br#"","message":{"role":"assistant","provider":""#,
    );
    p = push_json_escaped(out_buf, p, blob, prov_off, prov_len);
    p = push_bytes(out_buf, p, br#"","model":""#);
    p = push_json_escaped(out_buf, p, blob, model_off, model_len);
    p = push_bytes(out_buf, p, br#"","timestamp":"#);
    p = push_u64(out_buf, p, completed_ms);
    p = push_bytes(out_buf, p, br#","usage":{"input":"#);
    p = push_u64(out_buf, p, in_nc);
    p = push_bytes(out_buf, p, br#","output":"#);
    p = push_u64(out_buf, p, out_tot);
    p = push_bytes(out_buf, p, br#","cacheRead":"#);
    p = push_u64(out_buf, p, cache_r);
    p = push_bytes(out_buf, p, br#","cacheWrite":"#);
    p = push_u64(out_buf, p, cache_w);
    p = push_bytes(out_buf, p, br#","reasoning":"#);
    p = push_u64(out_buf, p, reas);
    p = push_bytes(out_buf, p, br#","totalTokens":"#);
    p = push_u64(out_buf, p, total_tok);
    p = push_bytes(
        out_buf,
        p,
        br#","cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}}}}"#,
    );
    p = push_bytes(out_buf, p, b"\n");
    p.unwrap_or(0)
}

#[inline]
fn skip_ws(buf: &[u8], mut i: usize, end: usize) -> usize {
    while i < end && matches!(buf[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

#[inline]
fn skip_json_string(buf: &[u8], pos: usize, end: usize) -> usize {
    if pos >= end || buf[pos] != b'"' {
        return pos;
    }
    let mut i = pos + 1;
    while i < end {
        match buf[i] {
            b'\\' => i = (i + 2).min(end),
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    end
}

fn skip_json_value(buf: &[u8], pos: usize, end: usize) -> usize {
    let mut i = skip_ws(buf, pos, end);
    if i >= end {
        return end;
    }
    match buf[i] {
        b'"' => skip_json_string(buf, i, end),
        b'{' | b'[' => {
            let mut depth = 0usize;
            while i < end {
                match buf[i] {
                    b'"' => {
                        i = skip_json_string(buf, i, end);
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        if depth <= 1 {
                            return i + 1;
                        }
                        depth -= 1;
                    }
                    _ => {}
                }
                i += 1;
            }
            end
        }
        _ => {
            while i < end && !matches!(buf[i], b',' | b'}' | b']') {
                i += 1;
            }
            i
        }
    }
}

#[inline]
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

pub fn scan_jsonl_rust(buf: &[u8], out_totals: &mut [u64; 6]) -> u64 {
    let total_len = buf.len();
    let mut i = 0usize;
    let mut line_start = 0usize;
    while i < total_len {
        let ch = buf[i];
        if ch == b'\n' {
            line_start = i + 1;
            i += 1;
            continue;
        }
        if ch == b'{' && i >= 8 {
            let mut k = i;
            while k > line_start && matches!(buf[k - 1], b' ' | b'\t') {
                k -= 1;
            }
            let mut is_usage_obj = false;
            if k > line_start && buf[k - 1] == b':' {
                k -= 1;
                while k > line_start && matches!(buf[k - 1], b' ' | b'\t') {
                    k -= 1;
                }
                if k >= 7 && k - 7 >= line_start && &buf[k - 7..k] == br#""usage""# {
                    is_usage_obj = true;
                }
            }
            if is_usage_obj {
                let mut line_end = i + 1;
                while line_end < total_len && buf[line_end] != b'\n' {
                    line_end += 1;
                }
                if contains_bytes(&buf[line_start..line_end], br#""assistant""#) {
                    let mut cur = i + 1;
                    let mut u_in = 0u64;
                    let mut u_out = 0u64;
                    let mut u_cr = 0u64;
                    let mut u_cw = 0u64;
                    let mut u_reas = 0u64;
                    let mut saw_reas_primary = false;

                    while cur < line_end {
                        match buf[cur] {
                            b' ' | b'\t' | b',' | b'\r' => {
                                cur += 1;
                                continue;
                            }
                            b'}' => break,
                            b'"' => {}
                            _ => break,
                        }
                        let kstart = cur + 1;
                        let kend_after = skip_json_string(buf, cur, line_end);
                        if kend_after <= kstart {
                            break;
                        }
                        let key = &buf[kstart..kend_after - 1];
                        cur = skip_ws(buf, kend_after, line_end);
                        if cur >= line_end || buf[cur] != b':' {
                            break;
                        }
                        cur = skip_ws(buf, cur + 1, line_end);

                        let field_id = match key {
                            b"input" => 1u8,
                            b"output" => 2,
                            b"cacheRead" => 3,
                            b"cacheWrite" => 4,
                            b"reasoning" => 5,
                            b"reasoningTokens" => 6,
                            _ => 0,
                        };
                        if field_id != 0 && cur < line_end && buf[cur].is_ascii_digit() {
                            let mut num = 0u64;
                            while cur < line_end && buf[cur].is_ascii_digit() {
                                num = num
                                    .wrapping_mul(10)
                                    .wrapping_add(u64::from(buf[cur] - b'0'));
                                cur += 1;
                            }
                            while cur < line_end && !matches!(buf[cur], b',' | b'}') {
                                cur += 1;
                            }
                            match field_id {
                                1 => u_in = num,
                                2 => u_out = num,
                                3 => u_cr = num,
                                4 => u_cw = num,
                                5 => {
                                    u_reas = num;
                                    saw_reas_primary = true;
                                }
                                6 if !saw_reas_primary => u_reas = num,
                                _ => {}
                            }
                        } else {
                            cur = skip_json_value(buf, cur, line_end);
                        }
                    }

                    let out_vis = u_out.saturating_sub(u_reas);
                    let score = u_in
                        .wrapping_add(u_cw)
                        .wrapping_add(out_vis)
                        .wrapping_add(u_cr)
                        .wrapping_add(u_reas);
                    if score > 0 {
                        out_totals[0] = out_totals[0].wrapping_add(1);
                        out_totals[1] = out_totals[1].wrapping_add(u_in);
                        out_totals[2] = out_totals[2].wrapping_add(u_cr);
                        out_totals[3] = out_totals[3].wrapping_add(u_cw);
                        out_totals[4] = out_totals[4].wrapping_add(out_vis);
                        out_totals[5] = out_totals[5].wrapping_add(u_reas);
                    }
                }
                if line_end < total_len {
                    line_start = line_end + 1;
                    i = line_start;
                } else {
                    i = total_len;
                }
                continue;
            }
        }
        i += 1;
    }
    out_totals[0]
}

// ---------------------------------------------------------------------------
// Native streaming aggregator (`zenpi usage`) — zero Node.js / zero V8!
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageBucketTotals {
    pub turns: u64,
    pub input_non_cached: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output_non_reasoning: u64,
    pub reasoning: u64,
}

impl UsageBucketTotals {
    pub const fn from_raw(arr: [u64; 6]) -> Self {
        Self {
            turns: arr[0],
            input_non_cached: arr[1],
            cache_read: arr[2],
            cache_write: arr[3],
            output_non_reasoning: arr[4],
            reasoning: arr[5],
        }
    }

    pub const fn total_input(self) -> u64 {
        self.input_non_cached
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }

    pub const fn total_output(self) -> u64 {
        self.output_non_reasoning.saturating_add(self.reasoning)
    }

    pub const fn total_tokens(self) -> u64 {
        self.total_input().saturating_add(self.total_output())
    }

    pub fn add_assign(&mut self, other: Self) {
        self.turns = self.turns.saturating_add(other.turns);
        self.input_non_cached = self.input_non_cached.saturating_add(other.input_non_cached);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
        self.output_non_reasoning = self
            .output_non_reasoning
            .saturating_add(other.output_non_reasoning);
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageAggregateReport {
    pub root: String,
    pub backend: String,
    pub raisin_usage_native: bool,
    pub files_scanned: u64,
    pub bytes_scanned: u64,
    pub totals: UsageBucketTotals,
    pub by_day: BTreeMap<String, UsageBucketTotals>,
    pub by_model: BTreeMap<String, UsageBucketTotals>,
    pub by_project: BTreeMap<String, UsageBucketTotals>,
}

fn extract_json_str_field<'a>(line: &'a [u8], key: &[u8]) -> Option<&'a str> {
    let idx = line.windows(key.len()).position(|w| w == key)?;
    let mut i = idx + key.len();
    while i < line.len() && matches!(line[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= line.len() || line[i] != b':' {
        return None;
    }
    i += 1;
    while i < line.len() && matches!(line[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= line.len() || line[i] != b'"' {
        return None;
    }
    let start = i + 1;
    let end_after = skip_json_string(line, i, line.len());
    if end_after <= start {
        return None;
    }
    std::str::from_utf8(&line[start..end_after - 1]).ok()
}

fn scan_file_streaming(
    path: &Path,
    day_hint: &str,
    report: &mut UsageAggregateReport,
    buf: &mut Vec<u8>,
) -> io::Result<()> {
    let mut file = File::open(path)?;
    let mut carry = Vec::<u8>::new();
    let mut project_name = String::from("workspace");
    let mut file_totals = [0u64; 6];
    let mut raw_buf = [0u8; STREAM_CHUNK_BYTES];

    loop {
        let n = file.read(&mut raw_buf)?;
        if n == 0 {
            break;
        }
        report.bytes_scanned = report.bytes_scanned.saturating_add(n as u64);
        buf.clear();
        buf.extend_from_slice(&carry);
        buf.extend_from_slice(&raw_buf[..n]);
        carry.clear();

        let process_len = match buf.iter().rposition(|&b| b == b'\n') {
            Some(pos) => {
                carry.extend_from_slice(&buf[pos + 1..]);
                pos + 1
            }
            None => {
                carry.extend_from_slice(buf);
                continue;
            }
        };
        let chunk = &buf[..process_len];
        usage_ffi::scan_jsonl(chunk, &mut file_totals);
        accumulate_line_buckets(chunk, day_hint, &mut project_name, report);
    }

    if !carry.is_empty() {
        usage_ffi::scan_jsonl(&carry, &mut file_totals);
        accumulate_line_buckets(&carry, day_hint, &mut project_name, report);
    }

    let bucket = UsageBucketTotals::from_raw(file_totals);
    report.files_scanned = report.files_scanned.saturating_add(1);
    if bucket.turns > 0 {
        report.totals.add_assign(bucket);
        report
            .by_project
            .entry(project_name)
            .or_default()
            .add_assign(bucket);
        if !day_hint.is_empty() {
            report
                .by_day
                .entry(day_hint.to_owned())
                .or_default()
                .add_assign(bucket);
        }
    }
    Ok(())
}

fn accumulate_line_buckets(
    chunk: &[u8],
    day_hint: &str,
    project_name: &mut String,
    report: &mut UsageAggregateReport,
) {
    for line in chunk.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        if contains_bytes(line, br#""type":"session""#)
            && let Some(cwd) = extract_json_str_field(line, br#""cwd""#)
            && !cwd.is_empty()
        {
            *project_name = sanitize_project_basename(Path::new(cwd));
            continue;
        }
        if !contains_bytes(line, br#""usage""#) || !contains_bytes(line, br#""assistant""#) {
            continue;
        }
        let mut line_totals = [0u64; 6];
        usage_ffi::scan_jsonl(line, &mut line_totals);
        if line_totals[0] == 0 {
            continue;
        }
        let bucket = UsageBucketTotals::from_raw(line_totals);
        let model = extract_json_str_field(line, br#""model""#).unwrap_or("unknown");
        report
            .by_model
            .entry(model.to_owned())
            .or_default()
            .add_assign(bucket);
        if day_hint.is_empty()
            && let Some(ts) = extract_json_str_field(line, br#""timestamp""#)
            && ts.len() >= 10
        {
            report
                .by_day
                .entry(ts[..10].to_owned())
                .or_default()
                .add_assign(bucket);
        }
    }
}

/// Stream-scan Pi-v3 usage JSONL files under `root` (`<root>/sessions/YYYY-MM-DD/*.jsonl`
/// or flat `<root>/*.jsonl`), optionally filtered by inclusive `YYYY-MM-DD` bounds.
pub fn aggregate_usage_dir(
    root: &Path,
    since: Option<&str>,
    until: Option<&str>,
) -> io::Result<UsageAggregateReport> {
    let mut report = UsageAggregateReport {
        root: root.display().to_string(),
        backend: usage_ffi::backend_name().to_owned(),
        raisin_usage_native: usage_ffi::is_native_ffi_active(),
        ..UsageAggregateReport::default()
    };
    if !root.exists() {
        return Ok(report);
    }

    let sessions_dir = root.join(USAGE_SESSIONS_DIR_NAME);
    let scan_root = if sessions_dir.is_dir() {
        sessions_dir
    } else {
        root.to_path_buf()
    };

    let mut scratch = Vec::with_capacity(STREAM_CHUNK_BYTES + 4096);
    let mut entries: Vec<_> = fs::read_dir(&scan_root)?.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            let day = entry.file_name().to_string_lossy().into_owned();
            if let Some(s) = since
                && day.as_str() < s
            {
                continue;
            }
            if let Some(u) = until
                && day.as_str() > u
            {
                continue;
            }
            let mut files: Vec<_> = fs::read_dir(&path)?.filter_map(Result::ok).collect();
            files.sort_by_key(|e| e.file_name());
            for f in files {
                let Ok(fft) = f.file_type() else {
                    continue;
                };
                if fft.is_symlink() || !fft.is_file() {
                    continue;
                }
                let fpath = f.path();
                if fpath.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    let _ = scan_file_streaming(&fpath, &day, &mut report, &mut scratch);
                }
            }
        } else if ft.is_file() && path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            let _ = scan_file_streaming(&path, "", &mut report, &mut scratch);
        }
    }
    Ok(report)
}

pub fn format_usage_human(report: &UsageAggregateReport) -> String {
    let t = report.totals;
    let mut out = String::new();
    out.push_str(&format!(
        "zenpi usage ({}, root={})\n",
        report.backend, report.root
    ));
    out.push_str(&format!(
        "  files={}  bytes={}  turns={}\n",
        report.files_scanned, report.bytes_scanned, t.turns
    ));
    out.push_str(&format!(
        "  input_non_cached={}  cache_read={}  cache_write={}  output_visible={}  reasoning={}  total={}\n",
        t.input_non_cached,
        t.cache_read,
        t.cache_write,
        t.output_non_reasoning,
        t.reasoning,
        t.total_tokens()
    ));
    if !report.by_model.is_empty() {
        out.push_str("  by_model:\n");
        for (model, b) in &report.by_model {
            out.push_str(&format!(
                "    - {model}: turns={} total={} (in={} cr={} cw={} out={} reas={})\n",
                b.turns,
                b.total_tokens(),
                b.input_non_cached,
                b.cache_read,
                b.cache_write,
                b.output_non_reasoning,
                b.reasoning
            ));
        }
    }
    out
}
