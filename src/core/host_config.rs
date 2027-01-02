//! Dynamic host-injected runtime configuration (`ZPP-026`, Issue `#29` P0-2 & P1-7).
//!
//! Credentials, custom headers, proxy credentials, and CA cert overrides are
//! accepted strictly over headless stdin JSONL (never via `argv`), held only in
//! process memory, redacted from `Debug` / responses / WAL / `.jsonl` / `.slab`,
//! and validated fail-closed before mutating any live backend route.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

pub const MAX_CUSTOM_HEADERS: usize = 32;
pub const MAX_HEADER_NAME_BYTES: usize = 128;
pub const MAX_HEADER_VALUE_BYTES: usize = 4_096;
pub const MAX_CA_CERT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_SYSTEM_PROMPT_BYTES: usize = 256 * 1024;
pub const MAX_ATTACHMENT_ROOTS: usize = 16;

/// Forbidden hop-by-hop / framing headers that hosts must never inject.
const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-connection",
    "upgrade",
    "te",
];

/// Sensitive header names redacted in logs/receipts (keys still listed, values never).
const SECRET_HEADER_FRAGMENTS: &[&str] = &["auth", "key", "token", "secret", "cookie", "pass"];

/// In-memory-only host authentication override (never serialized to disk/WAL).
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostAuth {
    ApiKey {
        api_key: String,
        #[serde(default)]
        header: Option<String>,
        #[serde(default)]
        prefix: Option<String>,
    },
    Bearer {
        token: String,
    },
    None,
}

impl fmt::Debug for HostAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApiKey { header, prefix, .. } => f
                .debug_struct("ApiKey")
                .field("api_key", &"<redacted>")
                .field("header", header)
                .field("prefix", prefix)
                .finish(),
            Self::Bearer { .. } => f
                .debug_struct("Bearer")
                .field("token", &"<redacted>")
                .finish(),
            Self::None => write!(f, "None"),
        }
    }
}

impl HostAuth {
    pub fn secret_token(&self) -> Option<&str> {
        match self {
            Self::ApiKey { api_key, .. } if !api_key.is_empty() => Some(api_key.as_str()),
            Self::Bearer { token } if !token.is_empty() => Some(token.as_str()),
            _ => None,
        }
    }

    pub fn is_configured(&self) -> bool {
        self.secret_token().is_some()
    }
}

/// Validated in-memory HTTP network overrides for `ureq 3.4` (`Proxy::builder` + `RootCerts`).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HostNetworkConfig {
    pub http_proxy: Option<String>,
    pub no_proxy: Vec<String>,
    pub ca_cert_path: Option<PathBuf>,
    pub ca_cert_pem: Option<Vec<u8>>,
    pub custom_headers: BTreeMap<String, String>,
}

impl fmt::Debug for HostNetworkConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_keys: Vec<&String> = self.custom_headers.keys().collect();
        f.debug_struct("HostNetworkConfig")
            .field(
                "http_proxy",
                &self.http_proxy.as_deref().map(redact_proxy_url),
            )
            .field("no_proxy", &self.no_proxy)
            .field("ca_cert_path", &self.ca_cert_path)
            .field(
                "ca_cert_pem_bytes",
                &self.ca_cert_pem.as_ref().map(Vec::len),
            )
            .field("custom_header_keys", &header_keys)
            .finish()
    }
}

/// Dynamic host configuration payload accepted by `configure` and `switch_model_config`.
#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
pub struct HostConfigureRequest {
    #[serde(default, alias = "provider")]
    pub provider_id: Option<String>,
    #[serde(default, alias = "model")]
    pub model_id: Option<String>,
    #[serde(default)]
    pub wire_api: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub auth: Option<HostAuth>,
    #[serde(default)]
    pub custom_headers: BTreeMap<String, String>,
    #[serde(default, alias = "reasoning_effort")]
    pub reasoning_level: Option<String>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub http_proxy: Option<String>,
    #[serde(default)]
    pub no_proxy: Vec<String>,
    #[serde(default)]
    pub ca_cert_path: Option<String>,
    #[serde(default)]
    pub system_prompt_override: Option<String>,
    #[serde(default)]
    pub system_prompt_append: Option<String>,
    #[serde(default)]
    pub prompt_cache_key: Option<String>,
    #[serde(default)]
    pub attachment_roots: Option<Vec<String>>,
    #[serde(default)]
    pub event_format: Option<String>,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    #[serde(default)]
    pub max_retries: Option<u32>,
}

impl fmt::Debug for HostConfigureRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_keys: Vec<&String> = self.custom_headers.keys().collect();
        f.debug_struct("HostConfigureRequest")
            .field("provider_id", &self.provider_id)
            .field("model_id", &self.model_id)
            .field("wire_api", &self.wire_api)
            .field("base_url", &self.base_url)
            .field("auth", &self.auth)
            .field("custom_header_keys", &header_keys)
            .field("reasoning_level", &self.reasoning_level)
            .field("max_output_tokens", &self.max_output_tokens)
            .field("context_window", &self.context_window)
            .field(
                "http_proxy",
                &self.http_proxy.as_deref().map(redact_proxy_url),
            )
            .field("no_proxy", &self.no_proxy)
            .field("ca_cert_path", &self.ca_cert_path)
            .field(
                "system_prompt_override_len",
                &self.system_prompt_override.as_ref().map(String::len),
            )
            .field(
                "system_prompt_append_len",
                &self.system_prompt_append.as_ref().map(String::len),
            )
            .field("prompt_cache_key_set", &self.prompt_cache_key.is_some())
            .field("attachment_roots", &self.attachment_roots)
            .field("event_format", &self.event_format)
            .finish()
    }
}

/// Non-secret receipt returned to the host after `configure` / `switch_model_config`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostConfigureReceipt {
    pub provider_id: String,
    pub model_id: String,
    pub wire_api: String,
    pub base_url: String,
    pub auth_configured: bool,
    pub custom_header_keys: Vec<String>,
    pub reasoning_level: Option<String>,
    pub max_output_tokens: Option<u64>,
    pub context_window: Option<u64>,
    pub proxy_configured: bool,
    pub ca_cert_configured: bool,
    pub system_prompt_mode: String,
    pub prompt_cache_key_set: bool,
    pub attachment_roots_count: usize,
    pub event_format: String,
}

/// Active host-injected runtime policy stored in memory on `Agent` (never written to disk).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HostRuntimeOverrides {
    pub provider_id: Option<String>,
    pub reasoning_level: Option<String>,
    pub system_prompt_override: Option<String>,
    pub system_prompt_append: Option<String>,
    pub prompt_cache_key: Option<String>,
    pub attachment_roots: Vec<PathBuf>,
    pub network: HostNetworkConfig,
    pub last_configure: Option<HostConfigureRequest>,
}

impl fmt::Debug for HostRuntimeOverrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostRuntimeOverrides")
            .field("provider_id", &self.provider_id)
            .field("reasoning_level", &self.reasoning_level)
            .field(
                "system_prompt_override_len",
                &self.system_prompt_override.as_ref().map(String::len),
            )
            .field(
                "system_prompt_append_len",
                &self.system_prompt_append.as_ref().map(String::len),
            )
            .field("prompt_cache_key_set", &self.prompt_cache_key.is_some())
            .field("attachment_roots_count", &self.attachment_roots.len())
            .field("network", &self.network)
            .finish()
    }
}

/// Redact embedded proxy credentials (`http://user:pass@proxy:8080` -> `http://<redacted>@proxy:8080`).
pub fn redact_proxy_url(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(mut url) => {
            if !url.username().is_empty() || url.password().is_some() {
                let _ = url.set_username("redacted");
                let _ = url.set_password(None);
            }
            url.to_string()
        }
        Err(_) => "<invalid-proxy-url>".to_owned(),
    }
}

/// Validate an HTTP/HTTPS proxy URL (`socks*://` is rejected because `ureq`
/// builds without SOCKS support to keep zero extra crates).
pub fn validate_proxy_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2_048 || trimmed.chars().any(char::is_control) {
        return Err("http_proxy is empty or contains control characters".into());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("invalid http_proxy URL: {e}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "unsupported proxy scheme `{other}` (only http:// and https:// are supported)"
            ));
        }
    }
    if parsed.host_str().is_none() {
        return Err("http_proxy must include a host".into());
    }
    Ok(trimmed.to_owned())
}

/// Validate custom HTTP headers against CRLF/control injection and hop-by-hop smuggling.
pub fn validate_custom_headers(
    headers: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    if headers.len() > MAX_CUSTOM_HEADERS {
        return Err(format!(
            "custom_headers exceeds maximum of {MAX_CUSTOM_HEADERS}"
        ));
    }
    let mut validated = BTreeMap::new();
    for (name, value) in headers {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty()
            || trimmed_name.len() > MAX_HEADER_NAME_BYTES
            || !trimmed_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(format!("invalid custom header name `{trimmed_name}`"));
        }
        let lower = trimmed_name.to_ascii_lowercase();
        if FORBIDDEN_HEADERS.contains(&lower.as_str()) {
            return Err(format!("forbidden custom header `{trimmed_name}`"));
        }
        if value.len() > MAX_HEADER_VALUE_BYTES
            || value
                .bytes()
                .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t'))
        {
            return Err(format!(
                "custom header `{trimmed_name}` contains forbidden control or CRLF bytes"
            ));
        }
        validated.insert(trimmed_name.to_owned(), value.clone());
    }
    Ok(validated)
}

/// Load and validate a PEM CA certificate bundle (`<= 2 MiB`, non-symlink regular file).
pub fn load_ca_cert_pem(path: &Path) -> Result<(PathBuf, Vec<u8>), String> {
    if path.as_os_str().is_empty() {
        return Err("ca_cert_path is empty".into());
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("ca_cert_path `{}`: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("ca_cert_path must be a regular non-symlink PEM file".into());
    }
    if meta.len() == 0 || meta.len() > MAX_CA_CERT_BYTES as u64 {
        return Err(format!(
            "ca_cert_path size must be between 1 and {MAX_CA_CERT_BYTES} bytes"
        ));
    }
    let bytes =
        fs::read(path).map_err(|e| format!("read ca_cert_path `{}`: {e}", path.display()))?;
    let mut cert_count = 0usize;
    for item in ureq::tls::parse_pem(&bytes) {
        if let Ok(ureq::tls::PemItem::Certificate(_)) = item {
            cert_count += 1;
        }
    }
    if cert_count == 0 {
        return Err("ca_cert_path does not contain any valid PEM X.509 certificate".into());
    }
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    Ok((canonical, bytes))
}

/// Canonicalize and validate host-authorized staging directories for out-of-workspace attachments.
pub fn canonicalize_attachment_roots(raw_roots: &[String]) -> Result<Vec<PathBuf>, String> {
    if raw_roots.len() > MAX_ATTACHMENT_ROOTS {
        return Err(format!(
            "attachment_roots exceeds maximum of {MAX_ATTACHMENT_ROOTS}"
        ));
    }
    let mut roots = Vec::with_capacity(raw_roots.len());
    for raw in raw_roots {
        if raw.trim().is_empty() || raw.contains('\0') || raw.chars().any(char::is_control) {
            return Err("attachment_roots entry is empty or contains control characters".into());
        }
        let path = PathBuf::from(raw);
        let canonical = path
            .canonicalize()
            .map_err(|e| format!("attachment_root `{raw}`: {e}"))?;
        if !canonical.is_dir() {
            return Err(format!("attachment_root `{raw}` is not a directory"));
        }
        if !roots.contains(&canonical) {
            roots.push(canonical);
        }
    }
    Ok(roots)
}

impl HostConfigureRequest {
    /// Validate all fields and materialize a non-secret-leaking [`HostNetworkConfig`] +
    /// canonicalized attachment roots.
    pub fn validate_and_extract(
        &self,
    ) -> Result<(HostNetworkConfig, Option<Vec<PathBuf>>), String> {
        if let Some(base_url) = &self.base_url {
            let parsed = Url::parse(base_url.trim())
                .map_err(|e| format!("invalid base_url `{base_url}`: {e}"))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err("base_url must use http:// or https://".into());
            }
        }
        if let Some(override_prompt) = &self.system_prompt_override
            && override_prompt.len() > MAX_SYSTEM_PROMPT_BYTES
        {
            return Err(format!(
                "system_prompt_override exceeds {MAX_SYSTEM_PROMPT_BYTES} bytes"
            ));
        }
        if let Some(append_prompt) = &self.system_prompt_append
            && append_prompt.len() > MAX_SYSTEM_PROMPT_BYTES
        {
            return Err(format!(
                "system_prompt_append exceeds {MAX_SYSTEM_PROMPT_BYTES} bytes"
            ));
        }
        if let Some(key) = &self.prompt_cache_key
            && (key.len() > 256 || key.chars().any(char::is_control))
        {
            return Err("prompt_cache_key is invalid".into());
        }
        if let Some(fmt) = &self.event_format
            && !matches!(fmt.as_str(), "full" | "slim")
        {
            return Err("event_format must be `full` or `slim`".into());
        }
        let custom_headers = validate_custom_headers(&self.custom_headers)?;
        let http_proxy = match &self.http_proxy {
            Some(raw) if !raw.trim().is_empty() => Some(validate_proxy_url(raw)?),
            _ => None,
        };
        let (ca_cert_path, ca_cert_pem) = match &self.ca_cert_path {
            Some(raw) if !raw.trim().is_empty() => {
                let (p, pem) = load_ca_cert_pem(Path::new(raw.trim()))?;
                (Some(p), Some(pem))
            }
            _ => (None, None),
        };
        let attachment_roots = match &self.attachment_roots {
            Some(roots) => Some(canonicalize_attachment_roots(roots)?),
            None => None,
        };
        Ok((
            HostNetworkConfig {
                http_proxy,
                no_proxy: self.no_proxy.clone(),
                ca_cert_path,
                ca_cert_pem,
                custom_headers,
            },
            attachment_roots,
        ))
    }

    /// Return a sanitized JSON summary safe for WAL fingerprinting and receipts
    /// (zero API keys, zero bearer tokens, zero header values, zero proxy passwords).
    pub fn redacted_summary_value(&self) -> Value {
        let mut safe_headers = Vec::with_capacity(self.custom_headers.len());
        for (k, v) in &self.custom_headers {
            let lower = k.to_ascii_lowercase();
            let is_secret = SECRET_HEADER_FRAGMENTS
                .iter()
                .any(|frag| lower.contains(frag));
            safe_headers.push(json!({
                "key": k,
                "value_redacted": is_secret,
                "value_len": v.len(),
            }));
        }
        json!({
            "provider_id": self.provider_id,
            "model_id": self.model_id,
            "wire_api": self.wire_api,
            "base_url": self.base_url,
            "auth_configured": self.auth.as_ref().is_some_and(HostAuth::is_configured),
            "custom_headers": safe_headers,
            "reasoning_level": self.reasoning_level,
            "max_output_tokens": self.max_output_tokens,
            "context_window": self.context_window,
            "http_proxy": self.http_proxy.as_deref().map(redact_proxy_url),
            "no_proxy": self.no_proxy,
            "ca_cert_path": self.ca_cert_path,
            "has_system_prompt_override": self.system_prompt_override.is_some(),
            "has_system_prompt_append": self.system_prompt_append.is_some(),
            "has_prompt_cache_key": self.prompt_cache_key.is_some(),
            "attachment_roots": self.attachment_roots,
            "event_format": self.event_format,
        })
    }
}
