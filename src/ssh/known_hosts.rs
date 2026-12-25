//! Fail-closed OpenSSH `known_hosts` parser, SHA-256 fingerprint calculator,
//! TOFU / MITM verifier, and atomic `0600` writer.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use ring::hmac;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::synergy::HostKeyChallenge;

use super::{DEFAULT_SSH_PORT, validate_host, wildcard_match};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Hard upper bound on `known_hosts` bytes read into memory (`2 MiB`).
pub const MAX_KNOWN_HOSTS_BYTES: usize = 2 * 1024 * 1024;

/// Errors emitted while parsing, verifying, or updating `known_hosts`.
#[derive(Debug, Error)]
pub enum KnownHostsError {
    #[error("invalid host key verification input: {0}")]
    InvalidInput(String),
    #[error("malformed known_hosts line {line}: {reason}")]
    MalformedEntry { line: usize, reason: String },
    #[error("unsupported hashed known_hosts marker on line {line}: `{marker}`")]
    UnsupportedHashedEntry { line: usize, marker: String },
    #[error("refusing to operate on symlink `{0}`")]
    SymlinkRefused(PathBuf),
    #[error("refusing to overwrite conflicting or revoked host key for `{host}`")]
    RefusedOverwrite { host: String },
    #[error("i/o error on known_hosts `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// OpenSSH `known_hosts` line marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownHostMarker {
    None,
    CertAuthority,
    Revoked,
}

/// One host token from the first field of a `known_hosts` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostPattern {
    Plain { pattern: String, negated: bool },
    Hashed { salt: Vec<u8>, hash: Vec<u8> },
}

/// Parsed entry from an OpenSSH `known_hosts` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownHostEntry {
    pub marker: KnownHostMarker,
    pub patterns: Vec<HostPattern>,
    pub key_type: String,
    pub key_blob: Vec<u8>,
    pub fingerprint_sha256: String,
    pub line_number: usize,
    pub raw_comment: Option<String>,
}

impl KnownHostEntry {
    pub fn is_hashed(&self) -> bool {
        self.patterns
            .iter()
            .any(|p| matches!(p, HostPattern::Hashed { .. }))
    }

    pub fn matches_host(&self, host: &str, port: u16) -> bool {
        let token = format_host_token(host, port);
        let (mut positive_hit, mut saw_positive) = (false, false);
        for pattern in &self.patterns {
            match pattern {
                HostPattern::Plain {
                    pattern,
                    negated: true,
                } if wildcard_match(pattern, &token, true) => {
                    return false;
                }
                HostPattern::Plain { negated: true, .. } => {}
                HostPattern::Plain {
                    pattern,
                    negated: false,
                } => {
                    saw_positive = true;
                    positive_hit |= wildcard_match(pattern, &token, true);
                }
                HostPattern::Hashed { salt, hash } => {
                    saw_positive = true;
                    positive_hit |= hashed_host_matches(salt, hash, &token);
                }
            }
        }
        saw_positive && positive_hit
    }
}

/// Parsed `known_hosts` file contents plus explicit hashed-entry visibility.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KnownHostsFile {
    pub entries: Vec<KnownHostEntry>,
    pub has_hashed_entries: bool,
}

/// Result of fail-closed host-key verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyVerification {
    Verified { fingerprint_sha256: String },
    Unknown(HostKeyChallenge),
    Mismatch(HostKeyChallenge),
    Revoked(HostKeyChallenge),
}

/// Format a host and port into OpenSSH canonical `known_hosts` host notation.
pub fn format_host_token(host: &str, port: u16) -> String {
    let lower = host.to_ascii_lowercase();
    if port == DEFAULT_SSH_PORT {
        lower
    } else {
        format!("[{lower}]:{port}")
    }
}

/// Compute OpenSSH canonical `SHA256:<unpadded-base64>` fingerprint.
pub fn sha256_fingerprint(key_blob: &[u8]) -> String {
    let digest = Sha256::digest(key_blob);
    format!("SHA256:{}", STANDARD_NO_PAD.encode(digest))
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> KnownHostsError + '_ {
    move |source| KnownHostsError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn malformed(line: usize, reason: impl Into<String>) -> KnownHostsError {
    KnownHostsError::MalformedEntry {
        line,
        reason: reason.into(),
    }
}

/// Parse an OpenSSH `known_hosts` document strictly without bypassing markers or hashes.
pub fn parse_known_hosts(content: &str) -> Result<KnownHostsFile, KnownHostsError> {
    let mut entries = Vec::new();
    let mut has_hashed_entries = false;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let Some(first) = fields.next() else {
            continue;
        };
        let (marker, hosts_field) = if first.starts_with('@') {
            let marker = match first {
                "@revoked" => KnownHostMarker::Revoked,
                "@cert-authority" => KnownHostMarker::CertAuthority,
                other => return Err(malformed(line_no, format!("unknown marker `{other}`"))),
            };
            let hosts = fields
                .next()
                .ok_or_else(|| malformed(line_no, "missing hosts field after marker"))?;
            (marker, hosts)
        } else {
            (KnownHostMarker::None, first)
        };

        let key_type = fields
            .next()
            .ok_or_else(|| malformed(line_no, "missing key type"))?
            .to_owned();
        let key_b64 = fields
            .next()
            .ok_or_else(|| malformed(line_no, "missing base64 key blob"))?;
        let key_blob = STANDARD
            .decode(key_b64)
            .map_err(|err| malformed(line_no, format!("invalid base64 key blob: {err}")))?;
        if key_blob.is_empty() {
            return Err(malformed(line_no, "empty key blob"));
        }

        let patterns = parse_host_patterns(hosts_field, line_no)?;
        has_hashed_entries |= patterns
            .iter()
            .any(|p| matches!(p, HostPattern::Hashed { .. }));
        let rest: Vec<&str> = fields.collect();
        let raw_comment = (!rest.is_empty()).then(|| rest.join(" "));
        let fingerprint_sha256 = sha256_fingerprint(&key_blob);

        entries.push(KnownHostEntry {
            marker,
            patterns,
            key_type,
            key_blob,
            fingerprint_sha256,
            line_number: line_no,
            raw_comment,
        });
    }

    Ok(KnownHostsFile {
        entries,
        has_hashed_entries,
    })
}

/// Fail-closed verification of a presented SSH host key against `known_hosts_path`.
pub fn verify_host_key(
    known_hosts_path: &Path,
    host: &str,
    port: u16,
    key_type: &str,
    key_blob: &[u8],
) -> Result<HostKeyVerification, KnownHostsError> {
    validate_key_inputs(host, port, key_type, key_blob)?;
    ensure_not_symlink(known_hosts_path)?;
    let fp = sha256_fingerprint(key_blob);

    let challenge = |prev: Option<String>, is_mismatch: bool| HostKeyChallenge {
        host: host.to_owned(),
        port,
        key_type: key_type.to_owned(),
        fingerprint_sha256: fp.clone(),
        previous_fingerprint: prev,
        is_mismatch,
    };

    let Some(bytes) = read_bounded_known_hosts(known_hosts_path)? else {
        return Ok(HostKeyVerification::Unknown(challenge(None, false)));
    };
    let content = String::from_utf8(bytes).map_err(|err| {
        KnownHostsError::InvalidInput(format!(
            "known_hosts `{}` is not valid UTF-8: {err}",
            known_hosts_path.display()
        ))
    })?;
    let parsed = parse_known_hosts(&content)?;

    let (mut matched_exact, mut previous_same_type, mut previous_any_type) = (false, None, None);
    for entry in parsed.entries.iter().filter(|e| e.matches_host(host, port)) {
        match entry.marker {
            KnownHostMarker::Revoked if entry.key_blob == key_blob => {
                return Ok(HostKeyVerification::Revoked(challenge(
                    Some(entry.fingerprint_sha256.clone()),
                    true,
                )));
            }
            KnownHostMarker::Revoked | KnownHostMarker::CertAuthority => {}
            KnownHostMarker::None if entry.key_type == key_type && entry.key_blob == key_blob => {
                matched_exact = true;
            }
            KnownHostMarker::None if entry.key_type == key_type => {
                previous_same_type.get_or_insert_with(|| entry.fingerprint_sha256.clone());
            }
            KnownHostMarker::None => {
                previous_any_type.get_or_insert_with(|| entry.fingerprint_sha256.clone());
            }
        }
    }

    if matched_exact {
        Ok(HostKeyVerification::Verified {
            fingerprint_sha256: fp,
        })
    } else if let Some(prev) = previous_same_type.or(previous_any_type) {
        Ok(HostKeyVerification::Mismatch(challenge(Some(prev), true)))
    } else {
        Ok(HostKeyVerification::Unknown(challenge(None, false)))
    }
}

/// Atomically persist a TOFU host key (`0600`, `fsync`, atomic `rename`, dir `fsync`).
pub fn record_tofu_entry(
    known_hosts_path: &Path,
    host: &str,
    port: u16,
    key_type: &str,
    key_blob: &[u8],
) -> Result<String, KnownHostsError> {
    validate_key_inputs(host, port, key_type, key_blob)?;
    ensure_not_symlink(known_hosts_path)?;
    let parent = known_hosts_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_private_parent_dir(parent)?;

    match verify_host_key(known_hosts_path, host, port, key_type, key_blob)? {
        HostKeyVerification::Verified { fingerprint_sha256 } => return Ok(fingerprint_sha256),
        HostKeyVerification::Mismatch(_) | HostKeyVerification::Revoked(_) => {
            return Err(KnownHostsError::RefusedOverwrite {
                host: format_host_token(host, port),
            });
        }
        HostKeyVerification::Unknown(_) => {}
    }

    let mut content = read_bounded_known_hosts(known_hosts_path)?.unwrap_or_default();
    if !content.is_empty() && !content.ends_with(b"\n") {
        content.push(b'\n');
    }
    let line = format!(
        "{} {} {}\n",
        format_host_token(host, port),
        key_type,
        STANDARD.encode(key_blob)
    );
    content.extend_from_slice(line.as_bytes());
    atomic_write_private(known_hosts_path, parent, &content)?;
    Ok(sha256_fingerprint(key_blob))
}

fn validate_key_inputs(
    host: &str,
    port: u16,
    key_type: &str,
    key_blob: &[u8],
) -> Result<(), KnownHostsError> {
    let inv = KnownHostsError::InvalidInput;
    validate_host(host).map_err(inv)?;
    if host.contains(',') || host.starts_with(['@', '|']) {
        return Err(inv(format!("host `{host}` contains known_hosts delimiter")));
    }
    if port == 0 {
        return Err(inv("port must be between 1 and 65535".to_owned()));
    }
    let bad_type = key_type.is_empty()
        || key_type.len() > 128
        || !key_type
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@' | '+'));
    if bad_type {
        return Err(inv(format!("invalid SSH key type `{key_type}`")));
    }
    if key_blob.is_empty() {
        return Err(inv("empty SSH key blob".to_owned()));
    }
    Ok(())
}

fn parse_host_patterns(field: &str, line: usize) -> Result<Vec<HostPattern>, KnownHostsError> {
    let mut patterns = Vec::new();
    for raw in field.split(',') {
        if raw.is_empty() {
            return Err(malformed(line, "empty host pattern"));
        }
        if raw.starts_with('|') {
            let parts: Vec<&str> = raw.split('|').collect();
            let &["", "1", salt_b64, hash_b64] = parts.as_slice() else {
                return Err(KnownHostsError::UnsupportedHashedEntry {
                    line,
                    marker: raw.to_owned(),
                });
            };
            let salt = STANDARD
                .decode(salt_b64)
                .map_err(|err| malformed(line, format!("invalid hashed host salt: {err}")))?;
            let hash = STANDARD
                .decode(hash_b64)
                .map_err(|err| malformed(line, format!("invalid hashed host digest: {err}")))?;
            if salt.is_empty() || hash.len() != 20 {
                return Err(malformed(line, "invalid HMAC-SHA1 salt/hash length"));
            }
            patterns.push(HostPattern::Hashed { salt, hash });
        } else if let Some(neg) = raw.strip_prefix('!') {
            if neg.is_empty() {
                return Err(malformed(line, "empty negated host pattern"));
            }
            patterns.push(HostPattern::Plain {
                pattern: neg.to_owned(),
                negated: true,
            });
        } else {
            patterns.push(HostPattern::Plain {
                pattern: raw.to_owned(),
                negated: false,
            });
        }
    }
    Ok(patterns)
}

fn hashed_host_matches(salt: &[u8], expected_hash: &[u8], host_token: &str) -> bool {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, salt);
    let tag = hmac::sign(&key, host_token.as_bytes());
    crate::security::constant_time_equal(tag.as_ref(), expected_hash)
}

fn ensure_not_symlink(path: &Path) -> Result<(), KnownHostsError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(KnownHostsError::SymlinkRefused(path.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_err(path)(source)),
    }
}

pub(crate) fn read_bounded_known_hosts(path: &Path) -> Result<Option<Vec<u8>>, KnownHostsError> {
    ensure_not_symlink(path)?;
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io_err(path)(source)),
    };
    let mut bytes = Vec::new();
    file.take((MAX_KNOWN_HOSTS_BYTES as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(io_err(path))?;
    if bytes.len() > MAX_KNOWN_HOSTS_BYTES {
        return Err(KnownHostsError::InvalidInput(format!(
            "known_hosts `{}` exceeds {MAX_KNOWN_HOSTS_BYTES} byte limit",
            path.display()
        )));
    }
    Ok(Some(bytes))
}

fn ensure_private_parent_dir(parent: &Path) -> Result<(), KnownHostsError> {
    let mut missing: Vec<PathBuf> = Vec::new();
    let mut cur = parent;
    loop {
        match fs::symlink_metadata(cur) {
            Ok(meta) => {
                if cur == parent {
                    if meta.file_type().is_symlink() {
                        return Err(KnownHostsError::SymlinkRefused(parent.to_path_buf()));
                    }
                    if !meta.is_dir() {
                        return Err(io_err(parent)(io::Error::new(
                            io::ErrorKind::NotADirectory,
                            "known_hosts parent is not a directory",
                        )));
                    }
                }
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                missing.push(cur.to_path_buf());
                match cur.parent() {
                    Some(next) if !next.as_os_str().is_empty() && next != cur => cur = next,
                    _ => break,
                }
            }
            Err(source) => return Err(io_err(cur)(source)),
        }
    }

    for dir in missing.into_iter().rev() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        let created = match builder.create(&dir) {
            Ok(()) => true,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => false,
            Err(source) => return Err(io_err(&dir)(source)),
        };
        #[cfg(unix)]
        verify_known_hosts_dir(&dir, created)?;
        #[cfg(not(unix))]
        let _ = created;
    }

    #[cfg(unix)]
    verify_known_hosts_dir(parent, false)?;
    Ok(())
}

#[cfg(unix)]
fn verify_known_hosts_dir(dir: &Path, enforce_private: bool) -> Result<(), KnownHostsError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mut meta = fs::symlink_metadata(dir).map_err(io_err(dir))?;
    if meta.file_type().is_symlink() {
        return Err(KnownHostsError::SymlinkRefused(dir.to_path_buf()));
    }
    if !meta.is_dir() {
        return Err(io_err(dir)(io::Error::new(
            io::ErrorKind::NotADirectory,
            "expected directory",
        )));
    }
    let expected_uid = crate::pty_shell::current_euid();
    if meta.uid() != expected_uid {
        return Err(KnownHostsError::InvalidInput(format!(
            "known_hosts directory `{}` owned by uid {}, expected {expected_uid}",
            dir.display(),
            meta.uid()
        )));
    }
    if enforce_private {
        let mut perms = meta.permissions();
        perms.set_mode(0o700);
        fs::set_permissions(dir, perms).map_err(io_err(dir))?;
        meta = fs::symlink_metadata(dir).map_err(io_err(dir))?;
        if meta.file_type().is_symlink() {
            return Err(KnownHostsError::SymlinkRefused(dir.to_path_buf()));
        }
    }
    let mode = meta.mode() & 0o777;
    let bad_mask = if enforce_private { 0o077 } else { 0o022 };
    if mode & bad_mask != 0 {
        return Err(KnownHostsError::InvalidInput(format!(
            "insecure permissions {mode:#o} on known_hosts directory `{}`",
            dir.display()
        )));
    }
    Ok(())
}

fn atomic_write_private(target: &Path, parent: &Path, bytes: &[u8]) -> Result<(), KnownHostsError> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());

    let (temp_path, mut file) = loop {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".known_hosts.tmp.{pid}.{nanos}.{seq}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(source) => return Err(io_err(&candidate)(source)),
        }
    };

    let write_res = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            drop(file);
            fs::rename(&temp_path, target)
        });
    if let Err(source) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(io_err(target)(source));
    }
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(io_err(parent))
}
