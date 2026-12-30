//! Zenterm-parity L1 Tab (Workspace) & L2 Page (SubTab) layered profile spec
//! (`TabPageProfileSpec v1`) and 3-state `PageResidency`.
//!
//! Pure, terminal-independent and transport-independent platform contract shared
//! by TUI, `--solo`, headless/DAG, SSH reconnect (`ZPO-006`), and `zenterm`
//! `Workspace/Tab.meta["agent_profile"]` with zero leaf dependencies.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::approval::ApprovalMode;
use crate::synergy::{bento::PresetKind, tokens::AccentToken};

/// Schema version for `TabPageProfileSpec v1`.
pub const TAB_PAGE_PROFILE_SCHEMA_VERSION: u32 = 1;
/// Canonical `zenterm` metadata key mirroring this spec without SQLite migration.
pub const ZENTERM_AGENT_PROFILE_META_KEY: &str = "agent_profile";
/// Maximum allowlisted environment / auth-slot names per tab profile.
pub const MAX_ENV_REFS: usize = 64;
/// Maximum byte length of a single identifier or environment variable name.
pub const MAX_PROFILE_TOKEN_BYTES: usize = 128;
/// Maximum tool entries in an allow/deny list.
pub const MAX_TOOL_POLICY_ENTRIES: usize = 128;

/// Validation and cascade errors for layered tab/page profiles.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProfileError {
    #[error("unsupported profile schema version {found} (expected {expected})")]
    SchemaVersion { found: u32, expected: u32 },
    #[error("invalid profile identifier `{field}`")]
    InvalidIdentifier { field: &'static str },
    #[error("env_refs entry `{0}` contains literal value syntax (`=`) — key names only")]
    EnvRefContainsValue(String),
    #[error("env_refs entry `{0}` is forbidden (loader/shell/SSH hijack guard)")]
    ForbiddenEnvRef(String),
    #[error("env_refs entry `{0}` is not a valid environment variable or auth-slot name")]
    InvalidEnvRefSyntax(String),
    #[error("env_refs exceeds maximum of {MAX_ENV_REFS} entries")]
    TooManyEnvRefs,
    #[error("tools_policy exceeds maximum of {MAX_TOOL_POLICY_ENTRIES} entries")]
    TooManyToolEntries,
    #[error("invalid tool name `{0}` in tools_policy")]
    InvalidToolName(String),
    #[error("layout_template `{0}` is forbidden at L2 page layer (V182 F1)")]
    ForbiddenL2Layout(String),
    #[error("invalid profile JSON: {0}")]
    Json(String),
}

/// Canonical 3-level approval cascade rank matching Lean 4 `ProfileCascadeV1`
/// and `../raisin/verify/conformance/slab_abi_v1.tsv` (`PROF-001..004`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Default,
)]
pub enum ApprovalLevel {
    #[serde(rename = "readOnly", alias = "read_only")]
    #[default]
    ReadOnly,
    #[serde(rename = "workspaceWrite", alias = "workspace_write")]
    WorkspaceWrite,
    #[serde(rename = "fullAccess", alias = "full_access")]
    FullAccess,
}

impl ApprovalLevel {
    /// Numeric privilege rank (`0` = strictest, `2` = widest), matching Lean `ApprovalLevel.rank`.
    pub const fn rank(self) -> u8 {
        match self {
            Self::ReadOnly => 0,
            Self::WorkspaceWrite => 1,
            Self::FullAccess => 2,
        }
    }

    /// Return the more restrictive of two approval levels.
    pub const fn min_restrictive(self, other: Self) -> Self {
        if self.rank() <= other.rank() {
            self
        } else {
            other
        }
    }

    /// Parse canonical camelCase or snake_case name (`readOnly` / `workspaceWrite` / `fullAccess`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "readOnly" | "read_only" => Some(Self::ReadOnly),
            "workspaceWrite" | "workspace_write" => Some(Self::WorkspaceWrite),
            "fullAccess" | "full_access" => Some(Self::FullAccess),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "readOnly",
            Self::WorkspaceWrite => "workspaceWrite",
            Self::FullAccess => "fullAccess",
        }
    }

    /// Project a runtime [`ApprovalMode`] onto the canonical 3-level cascade rank.
    pub const fn from_approval_mode(mode: ApprovalMode) -> Self {
        match mode {
            ApprovalMode::Always
            | ApprovalMode::ReadOnly
            | ApprovalMode::PerTool
            | ApprovalMode::Headless => Self::ReadOnly,
            ApprovalMode::TrustedWorkspace | ApprovalMode::WorkerAllowAfterPreflight => {
                Self::WorkspaceWrite
            }
            ApprovalMode::Never => Self::FullAccess,
        }
    }

    /// Map back to a conservative runtime [`ApprovalMode`].
    pub const fn to_approval_mode(self) -> ApprovalMode {
        match self {
            Self::ReadOnly => ApprovalMode::ReadOnly,
            Self::WorkspaceWrite => ApprovalMode::TrustedWorkspace,
            Self::FullAccess => ApprovalMode::Never,
        }
    }
}

/// Stand-alone rank helper mirroring the v6 spec signature `approval_rank(level)`.
pub const fn approval_rank(level: ApprovalLevel) -> u8 {
    level.rank()
}

/// Tool allow/deny policy persisted at L0/L1/L2 (preserving `OC-002` deny-stickiness).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolsPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub denied_tools: BTreeSet<String>,
}

impl ToolsPolicy {
    pub fn validate(&self) -> Result<(), ProfileError> {
        if let Some(allowed) = &self.allowed_tools {
            if allowed.len() > MAX_TOOL_POLICY_ENTRIES {
                return Err(ProfileError::TooManyToolEntries);
            }
            for name in allowed {
                validate_tool_name(name)?;
            }
        }
        if self.denied_tools.len() > MAX_TOOL_POLICY_ENTRIES {
            return Err(ProfileError::TooManyToolEntries);
        }
        for name in &self.denied_tools {
            validate_tool_name(name)?;
        }
        Ok(())
    }

    /// Cascade child over parent. `denied_tools` is ALWAYS unioned (`OC-002`);
    /// `allowed_tools` is intersected when `explicit_confirm == false` so a child
    /// cannot silently re-enable tools restricted by a parent layer.
    pub fn cascade(&self, child: Option<&Self>, explicit_confirm: bool) -> Self {
        let Some(child) = child else {
            return self.clone();
        };
        let mut denied_tools = self.denied_tools.clone();
        denied_tools.extend(child.denied_tools.iter().cloned());

        let allowed_tools = match (&self.allowed_tools, &child.allowed_tools) {
            (None, None) => None,
            (Some(parent), None) => Some(parent.clone()),
            (None, Some(c)) => Some(c.clone()),
            (Some(parent), Some(c)) => {
                if explicit_confirm {
                    Some(c.clone())
                } else {
                    Some(parent.intersection(c).cloned().collect())
                }
            }
        }
        .map(|set| set.difference(&denied_tools).cloned().collect());

        Self {
            allowed_tools,
            denied_tools,
        }
    }

    pub fn is_tool_permitted(&self, tool: &str) -> bool {
        if self.denied_tools.contains(tool) {
            return false;
        }
        match &self.allowed_tools {
            Some(allowed) => allowed.contains(tool),
            None => true,
        }
    }
}

/// Memory residency tier attached to a Tab default or L2 Page override.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTier {
    /// Keep UI/render buffers warm while page is backgrounded.
    Resident,
    /// Hibernate render caches when quiescent (`<= 3 KiB` dirty, `< 2 ms` wake).
    #[default]
    LazyHibernate,
    /// Ephemeral read-only `/btw` side-branch sharing parent `PROT_READ` slab.
    EphemeralBtw,
}

/// L2 Page layout template (`Freeform` or one of the 5 named `PresetKind`s).
///
/// `Solo` and workspace-global `Dashboard` are strictly excluded at L2 per
/// `zenterm` `V182` Flaw `F1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(tag = "kind", content = "preset", rename_all = "snake_case")]
pub enum PageLayoutTemplate {
    #[default]
    Freeform,
    PresetTemplate(PresetKind),
}

impl PageLayoutTemplate {
    /// Parse a string layout token, explicitly rejecting `solo` and `dashboard`.
    pub fn parse_l2(raw: &str) -> Result<Self, ProfileError> {
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "solo" | "dashboard" => Err(ProfileError::ForbiddenL2Layout(raw.to_owned())),
            "freeform" => Ok(Self::Freeform),
            "project" => Ok(Self::PresetTemplate(PresetKind::Project)),
            "goal" => Ok(Self::PresetTemplate(PresetKind::Goal)),
            "learn" => Ok(Self::PresetTemplate(PresetKind::Learn)),
            "review" => Ok(Self::PresetTemplate(PresetKind::Review)),
            "session" => Ok(Self::PresetTemplate(PresetKind::Session)),
            _ => Err(ProfileError::ForbiddenL2Layout(raw.to_owned())),
        }
    }
}

/// Allowlisted environment variable / auth-slot names ONLY (`0` literal values).
///
/// Hard-rejects loader, shell, and SSH hijack keys (`LD_*`, `DYLD_*`, `PATH`,
/// `HOME`, `SSH_*`, `GIT_SSH*`) and any `KEY=VALUE` literal assignment syntax.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct EnvRefAllowlist {
    keys: BTreeSet<String>,
}

impl EnvRefAllowlist {
    pub fn new() -> Self {
        Self {
            keys: BTreeSet::new(),
        }
    }

    pub fn from_keys<I, S>(iter: I) -> Result<Self, ProfileError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut out = Self::new();
        for key in iter {
            out.insert(key.into())?;
        }
        Ok(out)
    }

    pub fn insert(&mut self, key: String) -> Result<(), ProfileError> {
        validate_env_ref_key(&key)?;
        if !self.keys.contains(&key) && self.keys.len() >= MAX_ENV_REFS {
            return Err(ProfileError::TooManyEnvRefs);
        }
        self.keys.insert(key);
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.keys.len() > MAX_ENV_REFS {
            return Err(ProfileError::TooManyEnvRefs);
        }
        for key in &self.keys {
            validate_env_ref_key(key)?;
        }
        Ok(())
    }

    pub fn keys(&self) -> &BTreeSet<String> {
        &self.keys
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn contains(&self, key: &str) -> bool {
        self.keys.contains(key)
    }
}

impl TryFrom<Vec<String>> for EnvRefAllowlist {
    type Error = ProfileError;

    fn try_from(values: Vec<String>) -> Result<Self, Self::Error> {
        Self::from_keys(values)
    }
}

impl From<EnvRefAllowlist> for Vec<String> {
    fn from(value: EnvRefAllowlist) -> Self {
        value.keys.into_iter().collect()
    }
}

/// Validate a single environment / auth-slot reference name (zero literal values).
pub fn validate_env_ref_key(raw: &str) -> Result<(), ProfileError> {
    if raw.contains('=') {
        return Err(ProfileError::EnvRefContainsValue(raw.to_owned()));
    }
    if raw.is_empty() || raw.len() > MAX_PROFILE_TOKEN_BYTES {
        return Err(ProfileError::InvalidEnvRefSyntax(raw.to_owned()));
    }
    let bytes = raw.as_bytes();
    let valid_first = bytes[0].is_ascii_alphabetic() || bytes[0] == b'_';
    let valid_rest = bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_');
    if !valid_first || !valid_rest {
        return Err(ProfileError::InvalidEnvRefSyntax(raw.to_owned()));
    }
    let upper = raw.to_ascii_uppercase();
    if upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || upper == "PATH"
        || upper == "HOME"
        || upper.starts_with("SSH_")
        || upper.starts_with("GIT_SSH")
    {
        return Err(ProfileError::ForbiddenEnvRef(raw.to_owned()));
    }
    Ok(())
}

fn validate_optional_token(value: Option<&str>, field: &'static str) -> Result<(), ProfileError> {
    if let Some(s) = value
        && (s.trim().is_empty()
            || s.len() > MAX_PROFILE_TOKEN_BYTES
            || s.chars().any(char::is_control))
    {
        return Err(ProfileError::InvalidIdentifier { field });
    }
    Ok(())
}

fn validate_tool_name(name: &str) -> Result<(), ProfileError> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(ProfileError::InvalidToolName(name.to_owned()));
    }
    Ok(())
}

const fn default_schema_version() -> u32 {
    TAB_PAGE_PROFILE_SCHEMA_VERSION
}

/// L0 Global defaults derived from `~/.zenpi/config.toml` (`ProviderProfile`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalProfileDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub approval_mode: ApprovalLevel,
    #[serde(default)]
    pub tools_policy: ToolsPolicy,
    #[serde(default = "default_accent")]
    pub accent: AccentToken,
    #[serde(default)]
    pub default_memory_tier: MemoryTier,
}

const fn default_accent() -> AccentToken {
    AccentToken::Cobalt
}

impl Default for GlobalProfileDefaults {
    fn default() -> Self {
        Self {
            provider_profile: None,
            model: None,
            reasoning_effort: None,
            approval_mode: ApprovalLevel::ReadOnly,
            tools_policy: ToolsPolicy::default(),
            accent: default_accent(),
            default_memory_tier: MemoryTier::LazyHibernate,
        }
    }
}

impl GlobalProfileDefaults {
    pub fn validate(&self) -> Result<(), ProfileError> {
        validate_optional_token(self.provider_profile.as_deref(), "provider_profile")?;
        validate_optional_token(self.model.as_deref(), "model")?;
        validate_optional_token(self.reasoning_effort.as_deref(), "reasoning_effort")?;
        self.tools_policy.validate()?;
        Ok(())
    }
}

/// L1 Tab (Workspace) sparse profile override persisted in workspace checkpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectTabProfile {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<ApprovalLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_policy: Option<ToolsPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<AccentToken>,
    #[serde(default, skip_serializing_if = "EnvRefAllowlist::is_empty")]
    pub env_refs: EnvRefAllowlist,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_memory_tier: Option<MemoryTier>,
}

impl Default for ProjectTabProfile {
    fn default() -> Self {
        Self {
            schema_version: TAB_PAGE_PROFILE_SCHEMA_VERSION,
            provider_profile: None,
            model: None,
            reasoning_effort: None,
            approval_mode: None,
            tools_policy: None,
            accent: None,
            env_refs: EnvRefAllowlist::new(),
            default_memory_tier: None,
        }
    }
}

impl ProjectTabProfile {
    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.schema_version != TAB_PAGE_PROFILE_SCHEMA_VERSION {
            return Err(ProfileError::SchemaVersion {
                found: self.schema_version,
                expected: TAB_PAGE_PROFILE_SCHEMA_VERSION,
            });
        }
        validate_optional_token(self.provider_profile.as_deref(), "provider_profile")?;
        validate_optional_token(self.model.as_deref(), "model")?;
        validate_optional_token(self.reasoning_effort.as_deref(), "reasoning_effort")?;
        if let Some(policy) = &self.tools_policy {
            policy.validate()?;
        }
        self.env_refs.validate()?;
        Ok(())
    }

    pub fn to_zenterm_meta_value(&self) -> Result<serde_json::Value, ProfileError> {
        self.validate()?;
        serde_json::to_value(self).map_err(|e| ProfileError::Json(e.to_string()))
    }

    pub fn from_zenterm_meta_value(value: &serde_json::Value) -> Result<Self, ProfileError> {
        let parsed: Self =
            serde_json::from_value(value.clone()).map_err(|e| ProfileError::Json(e.to_string()))?;
        parsed.validate()?;
        Ok(parsed)
    }
}

/// L2 Page (SubTab) sparse profile override persisted on `HostSubtab`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageProfileOverride {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<ApprovalLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_policy: Option<ToolsPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_tier: Option<MemoryTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_template: Option<PageLayoutTemplate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_prefix: Option<bool>,
}

impl Default for PageProfileOverride {
    fn default() -> Self {
        Self {
            schema_version: TAB_PAGE_PROFILE_SCHEMA_VERSION,
            provider_profile: None,
            model: None,
            reasoning_effort: None,
            approval_mode: None,
            tools_policy: None,
            memory_tier: None,
            layout_template: None,
            pin_prefix: None,
        }
    }
}

impl PageProfileOverride {
    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.schema_version != TAB_PAGE_PROFILE_SCHEMA_VERSION {
            return Err(ProfileError::SchemaVersion {
                found: self.schema_version,
                expected: TAB_PAGE_PROFILE_SCHEMA_VERSION,
            });
        }
        validate_optional_token(self.provider_profile.as_deref(), "provider_profile")?;
        validate_optional_token(self.model.as_deref(), "model")?;
        validate_optional_token(self.reasoning_effort.as_deref(), "reasoning_effort")?;
        if let Some(policy) = &self.tools_policy {
            policy.validate()?;
        }
        Ok(())
    }

    pub fn to_zenterm_meta_value(&self) -> Result<serde_json::Value, ProfileError> {
        self.validate()?;
        serde_json::to_value(self).map_err(|e| ProfileError::Json(e.to_string()))
    }

    pub fn from_zenterm_meta_value(value: &serde_json::Value) -> Result<Self, ProfileError> {
        let parsed: Self =
            serde_json::from_value(value.clone()).map_err(|e| ProfileError::Json(e.to_string()))?;
        parsed.validate()?;
        Ok(parsed)
    }
}

/// Complete v1 layered spec combining Global (L0), Tab (L1), and Page (L2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabPageProfileSpec {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub global: GlobalProfileDefaults,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<ProjectTabProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<PageProfileOverride>,
}

impl Default for TabPageProfileSpec {
    fn default() -> Self {
        Self {
            schema_version: TAB_PAGE_PROFILE_SCHEMA_VERSION,
            global: GlobalProfileDefaults::default(),
            tab: None,
            page: None,
        }
    }
}

impl TabPageProfileSpec {
    pub fn resolve(&self, explicit_confirm: bool) -> Result<EffectiveProfile, ProfileError> {
        if self.schema_version != TAB_PAGE_PROFILE_SCHEMA_VERSION {
            return Err(ProfileError::SchemaVersion {
                found: self.schema_version,
                expected: TAB_PAGE_PROFILE_SCHEMA_VERSION,
            });
        }
        EffectiveProfile::resolve(
            &self.global,
            self.tab.as_ref(),
            self.page.as_ref(),
            explicit_confirm,
        )
    }
}

/// Concrete resolved profile resulting from the 3-layer cascade
/// (`Global -> L1 Tab -> L2 Page`), persisted inside `SessionRecoverySnapshot`
/// so SSH reconnects preserve exact `approval_mode` and `tools_policy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectiveProfile {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub approval_mode: ApprovalLevel,
    #[serde(default)]
    pub approval_clamped: bool,
    #[serde(default)]
    pub explicit_confirm_used: bool,
    #[serde(default)]
    pub tools_policy: ToolsPolicy,
    pub accent: AccentToken,
    #[serde(default, skip_serializing_if = "EnvRefAllowlist::is_empty")]
    pub env_refs: EnvRefAllowlist,
    pub memory_tier: MemoryTier,
    pub layout_template: PageLayoutTemplate,
    pub pin_prefix: bool,
}

impl EffectiveProfile {
    /// Resolve `Global -> L1 Tab -> L2 Page` enforcing `ProfileCascadeV1`:
    /// `approval_rank(effective) <= approval_rank(tab_effective)` whenever
    /// `explicit_confirm == false`.
    pub fn resolve(
        global: &GlobalProfileDefaults,
        tab_override: Option<&ProjectTabProfile>,
        page_override: Option<&PageProfileOverride>,
        explicit_confirm: bool,
    ) -> Result<Self, ProfileError> {
        global.validate()?;
        if let Some(tab) = tab_override {
            tab.validate()?;
        }
        if let Some(page) = page_override {
            page.validate()?;
        }

        let tab_approval = tab_override
            .and_then(|t| t.approval_mode)
            .unwrap_or(global.approval_mode);
        let (approval_mode, approval_clamped, explicit_confirm_used) =
            match page_override.and_then(|p| p.approval_mode) {
                None => (tab_approval, false, false),
                Some(page_approval) => {
                    if explicit_confirm {
                        (
                            page_approval,
                            false,
                            page_approval.rank() > tab_approval.rank(),
                        )
                    } else {
                        let clamped = tab_approval.min_restrictive(page_approval);
                        (clamped, page_approval.rank() > tab_approval.rank(), false)
                    }
                }
            };

        let tab_tools = global
            .tools_policy
            .cascade(tab_override.and_then(|t| t.tools_policy.as_ref()), true);
        let tools_policy = tab_tools.cascade(
            page_override.and_then(|p| p.tools_policy.as_ref()),
            explicit_confirm,
        );

        let provider_profile = page_override
            .and_then(|p| p.provider_profile.clone())
            .or_else(|| tab_override.and_then(|t| t.provider_profile.clone()))
            .or_else(|| global.provider_profile.clone());

        let model = page_override
            .and_then(|p| p.model.clone())
            .or_else(|| tab_override.and_then(|t| t.model.clone()))
            .or_else(|| global.model.clone());

        let reasoning_effort = page_override
            .and_then(|p| p.reasoning_effort.clone())
            .or_else(|| tab_override.and_then(|t| t.reasoning_effort.clone()))
            .or_else(|| global.reasoning_effort.clone());

        let accent = tab_override.and_then(|t| t.accent).unwrap_or(global.accent);

        let env_refs = tab_override.map(|t| t.env_refs.clone()).unwrap_or_default();

        let memory_tier = page_override
            .and_then(|p| p.memory_tier)
            .or_else(|| tab_override.and_then(|t| t.default_memory_tier))
            .unwrap_or(global.default_memory_tier);

        let layout_template = page_override
            .and_then(|p| p.layout_template)
            .unwrap_or(PageLayoutTemplate::Freeform);

        let pin_prefix = page_override.and_then(|p| p.pin_prefix).unwrap_or(false);

        let resolved = Self {
            schema_version: TAB_PAGE_PROFILE_SCHEMA_VERSION,
            provider_profile,
            model,
            reasoning_effort,
            approval_mode,
            approval_clamped,
            explicit_confirm_used,
            tools_policy,
            accent,
            env_refs,
            memory_tier,
            layout_template,
            pin_prefix,
        };
        resolved.validate()?;
        Ok(resolved)
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.schema_version != TAB_PAGE_PROFILE_SCHEMA_VERSION {
            return Err(ProfileError::SchemaVersion {
                found: self.schema_version,
                expected: TAB_PAGE_PROFILE_SCHEMA_VERSION,
            });
        }
        validate_optional_token(self.provider_profile.as_deref(), "provider_profile")?;
        validate_optional_token(self.model.as_deref(), "model")?;
        validate_optional_token(self.reasoning_effort.as_deref(), "reasoning_effort")?;
        self.tools_policy.validate()?;
        self.env_refs.validate()?;
        Ok(())
    }
}

/// Pure function matching Lean 4 `resolveEffectiveApproval` directly for conformance tests.
pub const fn resolve_effective_approval(
    global: ApprovalLevel,
    tab_override: Option<ApprovalLevel>,
    page_override: Option<ApprovalLevel>,
    explicit_confirm: bool,
) -> ApprovalLevel {
    let tab_eff = match tab_override {
        Some(t) => t,
        None => global,
    };
    match page_override {
        None => tab_eff,
        Some(p) => {
            if explicit_confirm {
                p
            } else {
                tab_eff.min_restrictive(p)
            }
        }
    }
}

// ============================================================================
// 3-State PageResidency (CHR-018 aligned, P0-TRAP-09 locked)
// ============================================================================

/// 3-state L2 Page residency model preventing live-turn, approval, and pinned
/// `/btw` data loss while letting quiescent pages hibernate to `<= 3 KiB` dirty RAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PageResidency {
    /// Focused foreground page with live render caches and UI repaint active.
    #[default]
    Active,
    /// Unfocused page with live work (streaming turn, pending approval, pinned `/btw`,
    /// or `MemoryTier::Resident`): UI repaint paused, active state NEVER dropped.
    BusyBackground,
    /// Quiescent background page (`phase_idle && !is_streaming && pending_approvals == 0
    /// && pinned_btw == 0`): markdown/transcript render caches dropped (`shrink_to(0)`),
    /// retaining only compact `32B * N` spine + `PROT_READ` slab mappings.
    Hibernated,
}

/// Live activity predicates observed when deciding whether a page may hibernate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PageActivitySnapshot {
    pub phase_idle: bool,
    pub is_streaming: bool,
    pub pending_approvals: usize,
    pub pinned_btw: usize,
    pub memory_tier: MemoryTier,
}

impl PageActivitySnapshot {
    /// True iff the page is completely quiescent and eligible for `Hibernated`.
    pub const fn can_hibernate(self) -> bool {
        self.phase_idle
            && !self.is_streaming
            && self.pending_approvals == 0
            && self.pinned_btw == 0
            && !matches!(self.memory_tier, MemoryTier::Resident)
    }
}

/// Input event driving the 3-state [`PageResidency`] state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageResidencyEvent {
    /// User focuses / activates the page.
    Focus,
    /// User switches away from the page.
    Blur(PageActivitySnapshot),
    /// A background stream / approval / `/btw` finished while unfocused.
    BackgroundQuiesced(PageActivitySnapshot),
}

/// Deterministic action receipt emitted on every [`PageResidency`] transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageResidencyTransition {
    pub from: PageResidency,
    pub to: PageResidency,
    pub drop_render_caches: bool,
    pub keep_slab_spine: bool,
    pub pause_ui_repaint: bool,
}

impl PageResidency {
    /// Compute the next residency state and cache-lifecycle actions without losing
    /// active streams, approvals, or pinned `/btw` scratch buffers.
    pub const fn transition(self, event: PageResidencyEvent) -> PageResidencyTransition {
        let to = match event {
            PageResidencyEvent::Focus => Self::Active,
            PageResidencyEvent::Blur(act) => {
                if act.can_hibernate() {
                    Self::Hibernated
                } else {
                    Self::BusyBackground
                }
            }
            PageResidencyEvent::BackgroundQuiesced(act) => match self {
                Self::Active => Self::Active,
                Self::BusyBackground | Self::Hibernated => {
                    if act.can_hibernate() {
                        Self::Hibernated
                    } else {
                        Self::BusyBackground
                    }
                }
            },
        };
        PageResidencyTransition {
            from: self,
            to,
            drop_render_caches: matches!(to, Self::Hibernated),
            keep_slab_spine: true,
            pause_ui_repaint: !matches!(to, Self::Active),
        }
    }
}

/// Compact per-page cache controller illustrating exact `shrink_to(0)` eviction on
/// `Hibernated` while keeping `spine_index_bytes` intact for `< 2 ms` wake.
#[derive(Debug, Clone, Default)]
pub struct HibernatablePageBuffers {
    pub residency: PageResidency,
    pub rendered_markdown: Vec<String>,
    pub transcript_lines: Vec<String>,
    pub active_stream_scratch: String,
    pub spine_entry_count: usize,
}

impl HibernatablePageBuffers {
    pub fn apply(&mut self, event: PageResidencyEvent) -> PageResidencyTransition {
        let tr = self.residency.transition(event);
        self.residency = tr.to;
        if tr.drop_render_caches {
            self.rendered_markdown.clear();
            self.rendered_markdown.shrink_to(0);
            self.transcript_lines.clear();
            self.transcript_lines.shrink_to(0);
        }
        tr
    }

    /// Estimate private dirty heap bytes retained by this page's render buffers + spine metadata.
    pub fn estimated_dirty_bytes(&self) -> usize {
        let md: usize = self
            .rendered_markdown
            .iter()
            .map(|s| s.capacity() + std::mem::size_of::<String>())
            .sum::<usize>()
            + self.rendered_markdown.capacity() * std::mem::size_of::<String>();
        let tr: usize = self
            .transcript_lines
            .iter()
            .map(|s| s.capacity() + std::mem::size_of::<String>())
            .sum::<usize>()
            + self.transcript_lines.capacity() * std::mem::size_of::<String>();
        let scratch = self.active_stream_scratch.capacity();
        // Compact 32B SpineEntryV1 index footprint (or lightweight metadata).
        let spine_meta = self.spine_entry_count.saturating_mul(32);
        md + tr + scratch + spine_meta
    }
}
