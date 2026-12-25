//! Lightweight slash-command grammar shared by the TUI and other hosts.
//!
//! A slash command is a control-plane message, not a prompt for the model.
//! Keeping the grammar here (rather than in the terminal event loop) lets the
//! TUI, a future GUI, and headless adapters make the same routing decision.
//! The parser intentionally does not execute anything and never performs
//! shell expansion: callers decide how a parsed command is authorized.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::synergy::bento::{PaneId, TabId};

pub mod actions;
pub mod format;
mod parse;

pub use parse::{
    agent_control, complete, cost_control, help, input_queue_control, mail_control, output_control,
    parse, resource_control, resource_input_candidate, rewind_control, route_input, tree_control,
};
use parse::{tokenize, validate_controls};

/// Maximum UTF-8 bytes accepted for one slash command.
pub const MAX_SLASH_INPUT_BYTES: usize = 16 * 1024;
/// Maximum raw UTF-8 bytes accepted for an explicit user-shell input.
pub const MAX_USER_SHELL_INPUT_BYTES: usize = 16 * 1024;

/// Keep retention parsing bounded before a host touches the filesystem.
/// Session directories are intentionally capped below this value as well;
/// larger policies are almost certainly an accidental destructive request.
pub const MAX_SESSION_GC_RETAIN_NEWEST: usize = 4096;
pub const MAX_SESSION_GC_AGE_SECONDS: u64 = u64::MAX / 1_000;

/// Wire/log schema version for the typed command representation.  This is
/// independent from the execution-blueprint version so hosts can evolve the
/// command grammar without rewriting old blueprint records.
pub const SLASH_SCHEMA_VERSION: u16 = 1;

/// The owner that should receive a parsed command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlashRoute {
    /// A local interactive operation (view state, configuration, or the
    /// first-class b3ehive concepts owned by zenpi).
    Local,
    /// A b3ehive runtime operation.  The parser only records its arguments;
    /// it must not start a competition or loop by itself.
    Runtime,
}

/// A user-facing command recognized at the beginning of an input buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum SlashCommand {
    /// Set the interactive execution posture. `None` toggles the current
    /// posture; `Some` sets it explicitly.
    Yolo {
        #[serde(default)]
        enabled: Option<bool>,
    },
    /// Show (`None`) or select the approval policy used for side-effecting
    /// tools. Omitting the mode never changes the policy.
    Approval {
        #[serde(default)]
        mode: Option<String>,
    },
    /// Show (`None`) or select the reasoning effort used by the next provider
    /// request. `default` restores the provider default (omits the field).
    Reasoning {
        #[serde(default)]
        level: Option<String>,
    },
    /// Show command help, optionally narrowed to one command name.
    Help { topic: Option<String> },
    /// Query the active model when omitted, or request a model change.
    Model { name: Option<String> },
    /// List the bounded model/profile catalog visible to the host.
    Models,
    /// Run redacted local configuration and runtime diagnostics.
    Doctor,
    /// Display recent session entries.
    History { limit: Option<usize> },
    /// Collect a bounded workspace/resource snapshot without contacting the
    /// provider. The optional path is resolved by the host.
    Resources { path: Option<String> },
    /// Inspect or mutate the user-owned BentoBox layout. Layout commands are
    /// local control-plane messages and never become provider prompts.
    Layout { action: LayoutAction },
    /// Focus or change visibility of one BentoBox pane.
    Pane { action: PaneAction },
    /// Switch the TUI into the Headless Agent Dashboard + Sugiyama Relation DAG.
    Dashboard,
    /// Inspect SSH fleet connection status and host recovery snapshots.
    Ssh {
        #[serde(default)]
        action: Option<String>,
    },
    /// Navigate the durable session owner. Parsing never touches the file
    /// system; hosts must execute supported actions explicitly.
    Session { action: SessionAction },
    /// Inspect or mutate the active session's durable mailbox. The mailbox
    /// owner remains the session host; parsing never opens a journal.
    Mailbox { action: MailboxAction },
    /// Replay or recover a bounded event suffix.
    Resume { sequence: Option<u64> },
    /// Inspect or explicitly resolve an uncertain operation without rerunning it.
    Recovery { action: RecoveryAction },
    /// Compact the current context through the host's context manager.
    Compact,
    /// Inspect a bounded file diff. The path remains workspace-relative data.
    Diff { path: Option<String> },
    /// Attach a workspace-relative file to the next provider turn.
    Attach { path: String },
    /// Resolve a pending side-effect approval.
    Approve {
        id: String,
        decision: ApproveDecision,
    },
    /// Display the current agent/runtime status.
    Status,
    /// Clear the visible transcript without deleting the durable journal.
    Clear,
    /// Open the trajectory viewer (TUI) or report trajectory/KV-cache stats.
    Trajectory,
    /// Ask the active request to stop.
    Cancel,
    /// Create, select, or close a top-level project workspace tab.
    Project { action: ProjectAction },
    /// Leave the interactive host.
    Exit,
    /// Operate on the active project's layer-2 worktree sub-tabs.
    Worktree { action: WorktreeAction },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectAction {
    List,
    Open {
        name: String,
    },
    Select {
        name: String,
    },
    Close {
        name: String,
    },
    /// Move a project tab to a zero-based position.
    Move {
        name: String,
        index: usize,
    },
    /// Rename a project tab.
    Rename {
        old: String,
        new: String,
    },
    /// Set a project tab's display style from a small named palette.
    Style {
        name: String,
        style: String,
    },
}

/// Layer-2 worktree sub-tab operations for the active project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum WorktreeAction {
    List,
    /// Create a new sub-tab: a fresh worktree, or "in place" (no worktree).
    Add {
        #[serde(default)]
        in_place: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    Select {
        index: usize,
    },
    Close {
        index: usize,
    },
    Move {
        index: usize,
        target: usize,
    },
    /// Rename one layer-2 tab.
    Rename {
        index: usize,
        name: String,
    },
    /// Adjust one layer-2 tab's default harness concurrency by `delta`.
    Concurrency {
        index: usize,
        delta: i32,
    },
}

/// Recovery decisions require explicit host confirmation and never dispatch work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RecoveryAction {
    Inspect,
    Retry { operation_id: String },
    Abandon { operation_id: String },
    AbandonAll,
}

/// Durable session operations exposed by `/session`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAction {
    New,
    List,
    Search {
        query: String,
    },
    Agents,
    Inspect {
        path: String,
    },
    Open {
        path: String,
    },
    ResumeLast,
    Fork {
        source: String,
        destination: String,
    },
    Export {
        source: String,
        destination: String,
    },
    Import {
        source: String,
        destination: String,
    },
    Migrate {
        source: String,
        destination: String,
    },
    Archive {
        path: String,
    },
    Unarchive {
        path: String,
    },
    Delete {
        path: String,
        confirmed: bool,
    },
    RetireMailbox {
        path: String,
        confirmed: bool,
    },
    Queue {
        source: String,
        recipient: String,
        request_id: String,
        payload: serde_json::Value,
        ttl_ms: u64,
    },
    Gc {
        policy: SessionGcPolicy,
    },
}

/// Slash projection of the typed protocol mailbox request. This keeps TUI
/// and headless hosts on the same command grammar while preserving the
/// protocol's bounded payload and explicit lifecycle transitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxAction {
    Send {
        recipient_session_id: String,
        message_id: String,
        text: String,
        ttl_ms: u64,
    },
    List {
        after_sequence: u64,
        limit: u16,
    },
    Acknowledge {
        message_id: String,
    },
    Claim {
        message_id: String,
    },
    Complete {
        message_id: String,
        outcome: crate::protocol::MailboxOutcome,
        result: Option<String>,
    },
}

/// Explicit retention and confirmation policy for `/session gc`.
///
/// A slash command must carry both retention dimensions and an explicit
/// confirmation token.  Keeping this as typed data prevents a host from
/// accidentally treating a bare `/session gc` as permission to delete files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SessionGcPolicy {
    pub retain_newest: usize,
    pub older_than_seconds: u64,
    pub confirm: bool,
}

/// Operations supported by `/layout`.
///
/// `tab: None` means the host's active tab. A headless host, which has no
/// terminal focus, uses the Project tab as its deterministic default. The
/// `Preset` operation selects a tab and restores its built-in geometry;
/// `Reset` removes the persisted customization for one tab (or the whole
/// profile when omitted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutAction {
    Show { tab: Option<TabId> },
    Preset { tab: Option<TabId> },
    Reset { tab: Option<TabId> },
    Save,
}

/// Operations supported by `/pane`.
///
/// A bare pane name is a focus request. Explicit visibility actions make the
/// intent unambiguous for headless clients and future GUI hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneAction {
    Show,
    Focus { pane: PaneId },
    Collapse { pane: PaneId },
    Expand { pane: PaneId },
    Toggle { pane: PaneId },
}

/// Slash-level approval intent. `Always` maps to an allow decision with the
/// host's remember flag; `Once` maps to a one-shot allow; `Deny` refuses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApproveDecision {
    Once,
    Always,
    Deny,
}

/// Host-routed 1-to-many subagent operations (`/agent` | `/subagents`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AgentControlAction {
    List,
    Status {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<String>,
    },
    Focus {
        node: String,
    },
    Spawn {
        node: String,
        prompt: String,
    },
    Send {
        node: String,
        text: String,
    },
    Approve {
        node: String,
        decision: ApproveDecision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Cancel {
        node: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

/// Host-routed peer-session mail operations (`/mail`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MailControlAction {
    List,
    Sessions,
    Send { session_id: String, text: String },
    Reply { message_id: String, text: String },
}

/// Host-routed turn-tree rewind control (`/rewind [entry_id|root]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RewindControlAction {
    Picker,
    Select { entry_id: String },
}

impl SlashCommand {
    /// Return the routing boundary for this command.
    pub const fn route(&self) -> SlashRoute {
        SlashRoute::Local
    }

    /// Canonical command spelling, useful for status messages and telemetry.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Yolo { .. } => "yolo",
            Self::Approval { .. } => "approval",
            Self::Reasoning { .. } => "reasoning",
            Self::Help { .. } => "help",
            Self::Model { .. } => "model",
            Self::Models => "models",
            Self::Doctor => "doctor",
            Self::History { .. } => "history",
            Self::Resources { .. } => "resources",
            Self::Layout { .. } => "layout",
            Self::Pane { .. } => "pane",
            Self::Dashboard => "dashboard",
            Self::Ssh { .. } => "ssh",
            Self::Session {
                action: SessionAction::New,
            } => "new",
            Self::Session { .. } => "session",
            Self::Mailbox { .. } => "mailbox",
            Self::Resume { .. } => "resume",
            Self::Recovery { .. } => "recovery",
            Self::Compact => "compact",
            Self::Diff { .. } => "diff",
            Self::Attach { .. } => "attach",
            Self::Approve { .. } => "approve",
            Self::Status => "status",
            Self::Clear => "clear",
            Self::Trajectory => "trajectory",
            Self::Cancel => "cancel",
            Self::Project { .. } => "project",
            Self::Exit => "exit",
            Self::Worktree { .. } => "worktree",
        }
    }

    /// Whether this command belongs to zenpi's first-class control surface
    /// rather than being ordinary prompt text or a delegated runtime call.
    pub const fn is_first_class(&self) -> bool {
        matches!(
            self,
            Self::Yolo { .. }
                | Self::Approval { .. }
                | Self::Reasoning { .. }
                | Self::Model { .. }
                | Self::Models
                | Self::Doctor
                | Self::Layout { .. }
                | Self::Pane { .. }
                | Self::Dashboard
                | Self::Ssh { .. }
                | Self::Session { .. }
                | Self::Mailbox { .. }
                | Self::Recovery { .. }
                | Self::Worktree { .. }
                | Self::Project { .. }
        )
    }

    /// Whether execution must be handed to an external runtime.
    pub const fn is_runtime(&self) -> bool {
        matches!(self.route(), SlashRoute::Runtime)
    }
}

/// A compact command catalogue for help text and completion.  Keeping this
/// as static data avoids pulling a command-line framework into the TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub route: SlashRoute,
    pub usage: &'static str,
    pub summary: &'static str,
}

const NO_ALIASES: &[&str] = &[];
const HELP_ALIASES: &[&str] = &["?"];
const SESSION_ALIASES: &[&str] = &["sessions", "agents"];
const EXIT_ALIASES: &[&str] = &["quit", "q"];

/// Retired slash commands and aliases kept reserved so invoking them returns
/// a deterministic retired-command error and never falls through to a skill,
/// prompt template, or LLM turn.
pub const RETIRED_COMMANDS: &[&str] = &[
    "persona",
    "personas",
    "goal",
    "plan",
    "blueprint",
    "bp",
    "learn",
    "compete",
    "loop",
    "addloop",
    "sync",
    "execute",
    "explore",
    "synergy",
];

/// Return the canonical retired command spelling if `name` (with optional
/// leading `/`) was retired in zenpi v0.3.
pub fn retired_command(name: &str) -> Option<&'static str> {
    let name = name.trim().strip_prefix('/').unwrap_or(name.trim());
    RETIRED_COMMANDS
        .iter()
        .copied()
        .find(|candidate| candidate.eq_ignore_ascii_case(name))
}

/// Preserve historical `request_fingerprint` normalization in headless replay
/// for committed runtime-intent requests (`/compete`, `/loop`, `/addloop`,
/// `/sync <req>`, `/execute`, `/explore`).
pub fn is_historical_runtime_intent(input: &str) -> bool {
    if input.trim().is_empty() || input.len() > MAX_SLASH_INPUT_BYTES {
        return false;
    }
    let trimmed = input.trim_start_matches(char::is_whitespace);
    if !trimmed.starts_with('/') || validate_controls(trimmed).is_err() {
        return false;
    }
    let body = trimmed[1..].trim();
    if body.is_empty() {
        return false;
    }
    let Ok(tokens) = tokenize(body) else {
        return false;
    };
    let Some(command) = tokens.first() else {
        return false;
    };
    let args = &tokens[1..];
    match command.to_ascii_lowercase().as_str() {
        "compete" | "loop" | "addloop" | "execute" | "explore" => true,
        "sync" => !args.join(" ").trim().is_empty(),
        _ => false,
    }
}

/// Commands exposed by the current control plane.
pub const COMMAND_SPECS: &[SlashCommandSpec] = &[
    SlashCommandSpec {
        name: "new",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/new",
        summary: "start a fresh conversation in the current project",
    },
    SlashCommandSpec {
        name: "yolo",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/yolo [on|off]",
        summary: "toggle (no argument) or set explicit allow-all execution posture",
    },
    SlashCommandSpec {
        name: "approval",
        aliases: &["approvals"],
        route: SlashRoute::Local,
        usage: "/approval [ask|always|never]",
        summary: "show (no argument) or set side-effect approval mode",
    },
    SlashCommandSpec {
        name: "reasoning",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/reasoning [default|advertised level]",
        summary: "show or select the model reasoning effort for the next request",
    },
    SlashCommandSpec {
        name: "project",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/project [list|open NAME|new NAME|select NAME|close NAME]",
        summary: "manage top-level project tabs (the unified workspace context)",
    },
    SlashCommandSpec {
        name: "help",
        aliases: HELP_ALIASES,
        route: SlashRoute::Local,
        usage: "/help [command]",
        summary: "show slash-command help",
    },
    SlashCommandSpec {
        name: "model",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/model [name]",
        summary: "show or select the provider model",
    },
    SlashCommandSpec {
        name: "models",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/models",
        summary: "list configured provider models and profiles",
    },
    SlashCommandSpec {
        name: "doctor",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/doctor",
        summary: "run redacted configuration and runtime diagnostics",
    },
    SlashCommandSpec {
        name: "history",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/history [count]",
        summary: "show recent session history",
    },
    SlashCommandSpec {
        name: "resources",
        aliases: &["resource"],
        route: SlashRoute::Local,
        usage: "/resources [path]",
        summary: "collect bounded workspace and host resource signals",
    },
    SlashCommandSpec {
        name: "layout",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/layout [show|preset [tab]|reset [tab]|save]",
        summary: "inspect or persist the BentoBox workspace layout",
    },
    SlashCommandSpec {
        name: "pane",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/pane [name|focus|collapse|expand|toggle NAME]",
        summary: "focus or change visibility of a BentoBox pane",
    },
    SlashCommandSpec {
        name: "dashboard",
        aliases: &["dag"],
        route: SlashRoute::Local,
        usage: "/dashboard",
        summary: "switch to the Headless Agent Dashboard and Sugiyama Relation DAG",
    },
    SlashCommandSpec {
        name: "ssh",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/ssh [status|hosts]",
        summary: "inspect remote SSH fleet status and recovery banners",
    },
    SlashCommandSpec {
        name: "session",
        aliases: SESSION_ALIASES,
        route: SlashRoute::Local,
        usage: "/session [list|agents|inspect PATH|open PATH|resume-last|fork SOURCE DEST|export SOURCE DEST|import SOURCE DEST|migrate SOURCE DEST|archive PATH --yes|unarchive PATH|delete PATH --yes|queue SOURCE RECIPIENT ID TTL_MS JSON|gc ...]",
        summary: "navigate durable sessions",
    },
    SlashCommandSpec {
        name: "mailbox",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/mailbox [send RECIPIENT ID TTL_MS TEXT|list [AFTER] [LIMIT]|ack ID|claim ID|complete ID succeeded|failed|abandoned [RESULT]]",
        summary: "exchange durable session messages",
    },
    SlashCommandSpec {
        name: "resume",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/resume [sequence]",
        summary: "replay or recover a bounded event suffix",
    },
    SlashCommandSpec {
        name: "recovery",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/recovery [inspect|retry ID --yes|abandon ID --yes|abandon-all --yes]",
        summary: "inspect uncertain operations or record an explicit recovery decision",
    },
    SlashCommandSpec {
        name: "compact",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/compact",
        summary: "compact context with a durable marker",
    },
    SlashCommandSpec {
        name: "diff",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/diff [path]",
        summary: "inspect bounded pending file changes",
    },
    SlashCommandSpec {
        name: "attach",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/attach <path>",
        summary: "attach a bounded workspace file to the next turn",
    },
    SlashCommandSpec {
        name: "approve",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/approve <id> once|always|deny",
        summary: "answer a pending side-effect request",
    },
    SlashCommandSpec {
        name: "status",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/status",
        summary: "show agent and runtime status",
    },
    SlashCommandSpec {
        name: "clear",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/clear",
        summary: "clear the visible transcript",
    },
    SlashCommandSpec {
        name: "trajectory",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/trajectory",
        summary: "inspect the agent trajectory, token usage and KV-cache reuse",
    },
    SlashCommandSpec {
        name: "cancel",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/cancel",
        summary: "cancel the active request",
    },
    SlashCommandSpec {
        name: "exit",
        aliases: EXIT_ALIASES,
        route: SlashRoute::Local,
        usage: "/exit",
        summary: "leave the interactive session",
    },
    SlashCommandSpec {
        name: "worktree",
        aliases: &["wt", "subtab"],
        route: SlashRoute::Local,
        usage: "/worktree [list] | add [--in-place] [name] | select N | close N | move N M",
        summary: "manage the active project layer-2 worktree sub-tabs",
    },
    SlashCommandSpec {
        name: "tree",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/tree [list [cursor [limit]]|enable|select ID|root|fork ID|root PATH|name ID NAME]",
        summary: "browse, select, fork, or name session branches",
    },
    SlashCommandSpec {
        name: "output",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/output read ARTIFACT CALL OFFSET LENGTH | /output cleanup [CALL] --yes",
        summary: "read or clean up spilled tool output artifacts",
    },
    SlashCommandSpec {
        name: "input",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/input [list|steer ID TEXT|follow-up ID TEXT|edit ID REV TEXT|cancel ID|mode LANE MODE]",
        summary: "inspect or edit queued runtime inputs",
    },
    SlashCommandSpec {
        name: "scheduled",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/scheduled [list|edit ID REV TEXT|cancel ID|retry ID]",
        summary: "inspect or edit inputs scheduled behind the active job (interactive host)",
    },
    SlashCommandSpec {
        name: "reload",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/reload [selection.json]",
        summary: "reload skills, templates, and text resources",
    },
    SlashCommandSpec {
        name: "skills",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/skills",
        summary: "list loaded skills",
    },
    SlashCommandSpec {
        name: "templates",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/templates",
        summary: "list loaded prompt templates",
    },
    SlashCommandSpec {
        name: "agent",
        aliases: &["subagents"],
        route: SlashRoute::Local,
        usage: "/agent [list|status [NODE]|focus NODE|spawn NODE PROMPT|send NODE MSG|approve NODE once|always|deny|cancel NODE]",
        summary: "manage live child subagents",
    },
    SlashCommandSpec {
        name: "mail",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/mail [list|inbox|sessions|send SESSION_ID MSG|reply MSG_ID MSG]",
        summary: "inspect or send cross-session mailbox messages",
    },
    SlashCommandSpec {
        name: "cost",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/cost",
        summary: "show session token usage and estimated USD cost",
    },
    SlashCommandSpec {
        name: "rewind",
        aliases: NO_ALIASES,
        route: SlashRoute::Local,
        usage: "/rewind [ENTRY_ID|root]",
        summary: "rewind the conversation branch to a previous turn",
    },
];

/// Look up a command specification by canonical name or alias.  The lookup
/// is case-insensitive and does not require a leading slash.
pub fn spec(name: &str) -> Option<&'static SlashCommandSpec> {
    let name = name.trim().strip_prefix('/').unwrap_or(name.trim());
    COMMAND_SPECS.iter().find(|candidate| {
        candidate.name.eq_ignore_ascii_case(name)
            || candidate
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(name))
    })
}

/// Exact (already lower-cased, slash-free) name or alias lookup used by the
/// parser, so the catalog is the only source of parsable command names.
fn spec_exact(name: &str) -> Option<&'static SlashCommandSpec> {
    COMMAND_SPECS
        .iter()
        .find(|candidate| candidate.name == name || candidate.aliases.contains(&name))
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SlashError {
    #[error("slash command is empty; type /help for available commands")]
    Empty,
    #[error("slash command exceeds {MAX_SLASH_INPUT_BYTES} bytes")]
    TooLong,
    #[error("slash command contains an unsupported control character")]
    ControlCharacter,
    #[error("user-shell input exceeds {MAX_USER_SHELL_INPUT_BYTES} bytes")]
    UserShellTooLong,
    #[error("user-shell input contains an unsupported control character")]
    UserShellControlCharacter,
    #[error("`!!` is not supported; use a single `!` for a local shell command")]
    UnsupportedUserShellExtension,
    #[error("unterminated quoted argument")]
    UnterminatedQuote,
    #[error("use /recovery inspect, /recovery retry ID --yes, or /recovery abandon ID --yes")]
    InvalidRecoveryAction,
    #[error("trailing escape in slash command")]
    TrailingEscape,
    #[error("unknown slash command `/{0}`; type /help")]
    UnknownCommand(String),
    #[error("slash command `/{0}` is retired and no longer supported; type /help")]
    RetiredCommand(&'static str),
    #[error("/{command} requires an argument")]
    MissingArgument { command: &'static str },
    #[error("/{command} received an unexpected argument")]
    UnexpectedArgument { command: &'static str },
    #[error("/{command} is a session control that this host does not support")]
    HostControl { command: &'static str },
    #[error("/history count must be a positive integer")]
    InvalidHistoryLimit,
    #[error("/resume sequence must be a non-negative integer")]
    InvalidResumeSequence,
    #[error("/session received an unknown action `/{action}`")]
    UnknownSessionAction { action: String },
    #[error("/session {action} requires a path")]
    MissingSessionPath { action: &'static str },
    #[error("/session {action} received an unexpected argument")]
    UnexpectedSessionArgument { action: &'static str },
    #[error("/session {action} requires explicit confirmation")]
    MissingSessionConfirmation { action: &'static str },
    #[error("/session queue payload must be valid JSON")]
    InvalidSessionPayload,
    #[error("/session queue TTL must be a positive bounded integer")]
    InvalidSessionTtl,
    #[error("/mailbox {action} received invalid arguments")]
    InvalidMailboxArgument { action: &'static str },
    #[error("/mailbox complete outcome must be succeeded, failed, or abandoned")]
    InvalidMailboxOutcome,
    #[error("/session gc {flag} must be a non-negative integer")]
    InvalidSessionGcValue { flag: &'static str },
    #[error("/session gc requires --retain-newest N --older-than-seconds N --yes")]
    MissingSessionGcPolicy,
    #[error("/session gc requires --yes confirmation")]
    MissingSessionGcConfirmation,
    #[error("/approve decision must be once, always, or deny")]
    InvalidApproveDecision,
    #[error("/layout has unknown action `/{action}`")]
    UnknownLayoutAction { action: String },
    #[error("/layout {action} requires a tab name")]
    MissingLayoutTab { action: &'static str },
    #[error("/layout {action} received an unexpected argument")]
    UnexpectedLayoutArgument { action: &'static str },
    #[error("unknown layout scope `{0}`; layout belongs to the active project workspace")]
    UnknownLayoutTab(String),
    #[error("/pane has unknown action `/{action}`")]
    UnknownPaneAction { action: String },
    #[error("/pane {action} requires a pane name")]
    MissingPaneName { action: &'static str },
    #[error("/pane {action} received an unexpected argument")]
    UnexpectedPaneArgument { action: &'static str },
    #[error("unknown pane `{0}`; use /help pane for pane names")]
    UnknownPane(String),
}

/// Classification result for an input buffer before it reaches the model.
///
/// Hosts should call [`route_input`] at their input boundary.  A `Slash`
/// value is control-plane data and a `UserShell` value is an explicit local
/// execution request; only a `Prompt` value is eligible for provider submission.
/// Keeping this small
/// enum next to the parser makes it difficult for one transport to silently
/// treat an unknown slash command as ordinary model text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputRoute {
    Prompt(String),
    Slash(SlashCommand),
    /// Trimmed raw input including the leading `!`. A bare `!` requests help.
    /// Shell syntax is preserved for the authorized shell owner, not parsed
    /// as slash-command arguments or executed by this routing layer.
    UserShell(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_text_is_not_a_command() {
        assert_eq!(parse("explain /status syntax").unwrap(), None);
    }

    #[test]
    fn retired_commands_return_deterministic_error_and_never_fall_through() {
        for name in RETIRED_COMMANDS {
            let input = format!("/{name} arg1");
            assert_eq!(
                parse(&input).unwrap_err(),
                SlashError::RetiredCommand(name),
                "expected RetiredCommand for {input}"
            );
            assert!(
                !resource_input_candidate(&input),
                "retired command {input} must not be a resource candidate"
            );
            assert!(
                spec(name).is_none(),
                "retired command {name} must not appear in COMMAND_SPECS"
            );
        }
        assert!(is_historical_runtime_intent("/compete --workers 2"));
        assert!(is_historical_runtime_intent("/addloop start audit"));
        assert!(is_historical_runtime_intent("/sync add feature"));
        assert!(!is_historical_runtime_intent("/sync"));
        assert!(!is_historical_runtime_intent("/status"));
    }

    #[test]
    fn quotes_and_escapes_are_decoded_without_shell_expansion() {
        assert_eq!(
            parse(r#"/attach "path with spaces""#).unwrap().unwrap(),
            SlashCommand::Attach {
                path: "path with spaces".into()
            }
        );
        assert_eq!(
            parse(r#"/attach path\ with\ spaces"#).unwrap().unwrap(),
            SlashCommand::Attach {
                path: "path with spaces".into()
            }
        );
    }

    #[test]
    fn layout_and_pane_commands_parse_to_bounded_typed_actions() {
        assert_eq!(
            parse("/layout preset project").unwrap(),
            Some(SlashCommand::Layout {
                action: LayoutAction::Preset {
                    tab: Some(TabId::Project),
                },
            })
        );
        assert_eq!(
            parse("/layout reset").unwrap(),
            Some(SlashCommand::Layout {
                action: LayoutAction::Reset { tab: None },
            })
        );
        assert_eq!(
            parse("/pane collapse gantt").unwrap(),
            Some(SlashCommand::Pane {
                action: PaneAction::Collapse {
                    pane: PaneId::Gantt
                },
            })
        );
        assert_eq!(
            parse("/pane terminal").unwrap(),
            Some(SlashCommand::Pane {
                action: PaneAction::Focus {
                    pane: PaneId::Terminal,
                },
            })
        );
    }

    #[test]
    fn layout_and_pane_commands_fail_closed_on_invalid_arguments() {
        assert!(matches!(
            parse("/layout preset unknown").unwrap_err(),
            SlashError::UnknownLayoutTab(_)
        ));
        assert!(matches!(
            parse("/layout save extra").unwrap_err(),
            SlashError::UnexpectedLayoutArgument { .. }
        ));
        assert!(matches!(
            parse("/pane collapse").unwrap_err(),
            SlashError::MissingPaneName { .. }
        ));
        assert!(matches!(
            parse("/pane nope").unwrap_err(),
            SlashError::UnknownPane(_)
        ));
    }

    #[test]
    fn session_gc_requires_explicit_bounded_policy_and_confirmation() {
        let command = parse("/session gc --older-than-seconds=3600 --retain-newest 3 --yes")
            .unwrap()
            .unwrap();
        assert_eq!(
            command,
            SlashCommand::Session {
                action: SessionAction::Gc {
                    policy: SessionGcPolicy {
                        retain_newest: 3,
                        older_than_seconds: 3600,
                        confirm: true,
                    },
                },
            }
        );
        assert!(matches!(
            parse("/session gc").unwrap_err(),
            SlashError::MissingSessionGcPolicy
        ));
        assert!(matches!(
            parse("/session gc --retain-newest 1 --older-than-seconds 1").unwrap_err(),
            SlashError::MissingSessionGcConfirmation
        ));
        assert!(matches!(
            parse("/session gc --retain-newest 999999 --older-than-seconds 1 --yes").unwrap_err(),
            SlashError::InvalidSessionGcValue {
                flag: "--retain-newest"
            }
        ));
        assert!(parse("/session gc --retain-newest 0 --older-than-seconds 0 --yes").is_err());
    }

    #[test]
    fn session_lifecycle_and_mailbox_commands_are_typed() {
        assert_eq!(
            parse("/session resume-last").unwrap(),
            Some(SlashCommand::Session {
                action: SessionAction::ResumeLast,
            })
        );
        assert_eq!(
            parse("/session archive child.jsonl --yes").unwrap(),
            Some(SlashCommand::Session {
                action: SessionAction::Archive {
                    path: "child.jsonl".into(),
                },
            })
        );
        assert!(matches!(
            parse("/session delete child.jsonl").unwrap_err(),
            SlashError::MissingSessionConfirmation { action: "delete" }
        ));
        assert_eq!(
            parse("/mailbox list 4 12").unwrap(),
            Some(SlashCommand::Mailbox {
                action: MailboxAction::List {
                    after_sequence: 4,
                    limit: 12,
                },
            })
        );
        assert_eq!(
            parse("/mailbox send recipient request-1 1000 hello world").unwrap(),
            Some(SlashCommand::Mailbox {
                action: MailboxAction::Send {
                    recipient_session_id: "recipient".into(),
                    message_id: "request-1".into(),
                    text: "hello world".into(),
                    ttl_ms: 1000,
                },
            })
        );
    }
}
