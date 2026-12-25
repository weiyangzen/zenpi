//! Pure side-effect-free parser, tokenizer, completion, and help formatter for slash commands.

use super::{
    AgentControlAction, ApproveDecision, COMMAND_SPECS, InputRoute, LayoutAction,
    MAX_SESSION_GC_AGE_SECONDS, MAX_SESSION_GC_RETAIN_NEWEST, MAX_SLASH_INPUT_BYTES,
    MAX_USER_SHELL_INPUT_BYTES, MailControlAction, MailboxAction, PaneAction, ProjectAction,
    RecoveryAction, RewindControlAction, SessionAction, SessionGcPolicy, SlashCommand, SlashError,
    SlashRoute, WorktreeAction, retired_command, spec, spec_exact,
};
use crate::synergy::bento::{PaneId, TabId};

/// Resource candidates are resolved by the Agent against its admitted snapshot.
/// This is not permission to submit unknown slash text to a provider. Built-in
/// and retired command names and aliases remain reserved, including malformed
/// arguments, so retired commands never fall through to a skill or template.
pub fn resource_input_candidate(input: &str) -> bool {
    let Some(body) = input.strip_prefix('/') else {
        return false;
    };
    let name = body.split_whitespace().next().unwrap_or("");
    !name.is_empty() && spec(name).is_none() && retired_command(name).is_none()
}

pub fn resource_control(input: &str) -> Option<&'static str> {
    if input
        .strip_prefix("/reload")
        .is_some_and(|tail| tail.starts_with(char::is_whitespace))
    {
        return Some("reload");
    }
    match input.trim() {
        "/reload" => Some("reload"),
        "/skills" => Some("skills"),
        "/templates" => Some("templates"),
        _ => None,
    }
}

/// Classify one user input without executing it.
pub fn route_input(input: &str) -> Result<InputRoute, SlashError> {
    let trimmed = input.trim();
    if trimmed.starts_with('!') {
        if input.len() > MAX_USER_SHELL_INPUT_BYTES {
            return Err(SlashError::UserShellTooLong);
        }
        if input
            .chars()
            .any(|character| character != '\n' && character != '\t' && character.is_control())
        {
            return Err(SlashError::UserShellControlCharacter);
        }
        if trimmed.starts_with("!!") {
            return Err(SlashError::UnsupportedUserShellExtension);
        }
        return Ok(InputRoute::UserShell(trimmed.to_owned()));
    }
    match parse(input)? {
        Some(command) => Ok(InputRoute::Slash(command)),
        None => Ok(InputRoute::Prompt(input.to_owned())),
    }
}

/// Parse an input buffer.
///
/// `Ok(None)` means the input is not a slash command. Call [`route_input`] to
/// distinguish ordinary model text from an explicit user-shell request. A
/// leading slash after optional whitespace is always a control command;
/// malformed or unknown commands never silently reach the model.
fn parse_worktree(args: &[String]) -> Result<WorktreeAction, SlashError> {
    use WorktreeAction as W;
    let bad = || SlashError::UnexpectedArgument {
        command: "worktree",
    };
    let index = |value: &str| value.parse::<usize>().map_err(|_| bad());
    let in_place = |value: &str| {
        value.eq_ignore_ascii_case("--in-place")
            || value.eq_ignore_ascii_case("inplace")
            || value.eq_ignore_ascii_case("in_place")
    };
    match args {
        [] => Ok(W::List),
        [a] if a.eq_ignore_ascii_case("list") => Ok(W::List),
        [a] if a.eq_ignore_ascii_case("add") => Ok(W::Add {
            in_place: false,
            name: None,
        }),
        [a, b] if a.eq_ignore_ascii_case("add") && in_place(b) => Ok(W::Add {
            in_place: true,
            name: None,
        }),
        [a, n] if a.eq_ignore_ascii_case("add") => Ok(W::Add {
            in_place: false,
            name: Some(n.trim().to_owned()),
        }),
        [a, b, n] if a.eq_ignore_ascii_case("add") && in_place(b) => Ok(W::Add {
            in_place: true,
            name: Some(n.trim().to_owned()),
        }),
        [a, n] if a.eq_ignore_ascii_case("select") => Ok(W::Select { index: index(n)? }),
        [a, n] if a.eq_ignore_ascii_case("close") => Ok(W::Close { index: index(n)? }),
        [a, n, m] if a.eq_ignore_ascii_case("move") => Ok(W::Move {
            index: index(n)?,
            target: index(m)?,
        }),
        [a, n, name] if a.eq_ignore_ascii_case("rename") => Ok(W::Rename {
            index: index(n)?,
            name: name.trim().to_owned(),
        }),
        [a, n, d] if a.eq_ignore_ascii_case("concurrency") || a.eq_ignore_ascii_case("conc") => {
            Ok(W::Concurrency {
                index: index(n)?,
                delta: d.parse::<i32>().map_err(|_| bad())?,
            })
        }
        _ => Err(bad()),
    }
}

pub fn parse(input: &str) -> Result<Option<SlashCommand>, SlashError> {
    if input.trim().is_empty() {
        return Ok(None);
    }
    if input.len() > MAX_SLASH_INPUT_BYTES {
        return if input.trim_start().starts_with('/') {
            Err(SlashError::TooLong)
        } else {
            Ok(None)
        };
    }
    let trimmed = input.trim_start_matches(char::is_whitespace);
    if !trimmed.starts_with('/') {
        return Ok(None);
    }
    validate_controls(trimmed)?;
    let body = trimmed[1..].trim();
    if body.is_empty() {
        return Err(SlashError::Empty);
    }
    let tokens = tokenize(body)?;
    let command = tokens.first().ok_or(SlashError::Empty)?;
    let command_lower = command.to_ascii_lowercase();
    let args = &tokens[1..];
    if let Some(retired) = retired_command(&command_lower) {
        return Err(SlashError::RetiredCommand(retired));
    }
    let spec = spec_exact(&command_lower)
        .ok_or_else(|| SlashError::UnknownCommand(command_lower.clone()))?;
    let parsed = match spec.name {
        "help" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedArgument { command: "help" });
            }
            SlashCommand::Help {
                topic: args.first().cloned(),
            }
        }
        "model" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedArgument { command: "model" });
            }
            SlashCommand::Model {
                name: args.first().cloned(),
            }
        }
        "models" => unit_command(args, "models", SlashCommand::Models)?,
        "doctor" => unit_command(args, "doctor", SlashCommand::Doctor)?,
        "history" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedArgument { command: "history" });
            }
            let limit = match args.first() {
                None => None, // No count means the host's default history window.
                Some(value) => {
                    let value = value
                        .parse::<usize>()
                        .map_err(|_| SlashError::InvalidHistoryLimit)?;
                    if value == 0 {
                        return Err(SlashError::InvalidHistoryLimit);
                    }
                    Some(value)
                }
            };
            SlashCommand::History { limit }
        }
        "resources" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedArgument {
                    command: "resources",
                });
            }
            SlashCommand::Resources {
                path: args.first().cloned(),
            }
        }
        "layout" => SlashCommand::Layout {
            action: parse_layout(args)?,
        },
        "pane" => SlashCommand::Pane {
            action: parse_pane(args)?,
        },
        "dashboard" => unit_command(args, "dashboard", SlashCommand::Dashboard)?,
        "ssh" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedArgument { command: "ssh" });
            }
            SlashCommand::Ssh {
                action: args.first().cloned(),
            }
        }
        "session" if command_lower != "agents" => SlashCommand::Session {
            action: parse_session(args)?,
        },
        "session" => SlashCommand::Session {
            action: if args.is_empty() {
                SessionAction::Agents
            } else {
                return Err(SlashError::UnexpectedSessionArgument { action: "agents" });
            },
        },
        "mailbox" => SlashCommand::Mailbox {
            action: parse_mailbox(args)?,
        },
        "resume" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedArgument { command: "resume" });
            }
            let sequence = args.first().map(|value| {
                value
                    .parse::<u64>()
                    .map_err(|_| SlashError::InvalidResumeSequence)
            });
            SlashCommand::Resume {
                sequence: sequence.transpose()?,
            }
        }
        "recovery" => SlashCommand::Recovery {
            action: match args {
                [] => RecoveryAction::Inspect,
                [action] if action.eq_ignore_ascii_case("inspect") => RecoveryAction::Inspect,
                [action, confirm]
                    if confirm == "--yes" && action.eq_ignore_ascii_case("abandon-all") =>
                {
                    RecoveryAction::AbandonAll
                }
                [action, operation_id, confirm]
                    if confirm == "--yes"
                        && !operation_id.trim().is_empty()
                        && operation_id.len() <= crate::protocol::MAX_ID_BYTES =>
                {
                    match action.to_ascii_lowercase().as_str() {
                        "retry" => RecoveryAction::Retry {
                            operation_id: operation_id.clone(),
                        },
                        "abandon" => RecoveryAction::Abandon {
                            operation_id: operation_id.clone(),
                        },
                        _ => return Err(SlashError::InvalidRecoveryAction),
                    }
                }
                _ => return Err(SlashError::InvalidRecoveryAction),
            },
        },
        "project" => match args {
            [] => SlashCommand::Project {
                action: ProjectAction::List,
            },
            [action] if action.eq_ignore_ascii_case("list") => SlashCommand::Project {
                action: ProjectAction::List,
            },
            [action, name]
                if action.eq_ignore_ascii_case("open") || action.eq_ignore_ascii_case("new") =>
            {
                SlashCommand::Project {
                    action: ProjectAction::Open {
                        name: name.trim().to_owned(),
                    },
                }
            }
            [action, name] if action.eq_ignore_ascii_case("select") => SlashCommand::Project {
                action: ProjectAction::Select {
                    name: name.trim().to_owned(),
                },
            },
            [action, name] if action.eq_ignore_ascii_case("close") => SlashCommand::Project {
                action: ProjectAction::Close {
                    name: name.trim().to_owned(),
                },
            },
            [action, name, value] if action.eq_ignore_ascii_case("move") => SlashCommand::Project {
                action: ProjectAction::Move {
                    name: name.trim().to_owned(),
                    index: value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| SlashError::UnexpectedArgument { command: "project" })?,
                },
            },
            [action, old, new] if action.eq_ignore_ascii_case("rename") => SlashCommand::Project {
                action: ProjectAction::Rename {
                    old: old.trim().to_owned(),
                    new: new.trim().to_owned(),
                },
            },
            [action, name, style] if action.eq_ignore_ascii_case("style") => {
                SlashCommand::Project {
                    action: ProjectAction::Style {
                        name: name.trim().to_owned(),
                        style: style.trim().to_owned(),
                    },
                }
            }
            _ => return Err(SlashError::UnexpectedArgument { command: "project" }),
        },
        "yolo" => {
            let enabled = match args {
                [] => None,
                [value] if value.eq_ignore_ascii_case("on") => Some(true),
                [value] if value.eq_ignore_ascii_case("off") => Some(false),
                _ => return Err(SlashError::UnexpectedArgument { command: "yolo" }),
            };
            SlashCommand::Yolo { enabled }
        }
        "new" => unit_command(
            args,
            "new",
            SlashCommand::Session {
                action: SessionAction::New,
            },
        )?,
        "approval" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedArgument {
                    command: "approval",
                });
            }
            let mode = args.first().cloned();
            if let Some(mode) = &mode
                && !matches!(
                    mode.to_ascii_lowercase().as_str(),
                    "ask" | "always" | "never"
                )
            {
                return Err(SlashError::UnknownCommand(format!("approval mode {mode}")));
            }
            SlashCommand::Approval { mode }
        }
        "reasoning" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedArgument {
                    command: "reasoning",
                });
            }
            SlashCommand::Reasoning {
                level: args.first().cloned(),
            }
        }
        "skills" | "templates" if !args.is_empty() => {
            return Err(SlashError::UnexpectedArgument { command: spec.name });
        }
        // These session controls own dedicated grammars (`tree_control`,
        // `output_control`, `input_queue_control`, `resource_control`,
        // `agent_control`, `mail_control`, `cost_control`, `rewind_control`,
        // and the interactive scheduler) that hosts route before typed dispatch.
        "tree" | "output" | "input" | "scheduled" | "reload" | "skills" | "templates" | "agent"
        | "mail" | "cost" | "rewind" => {
            return Err(SlashError::HostControl { command: spec.name });
        }
        "compact" => unit_command(args, "compact", SlashCommand::Compact)?,
        "diff" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedArgument { command: "diff" });
            }
            SlashCommand::Diff {
                path: args.first().cloned(),
            }
        }
        "attach" => {
            if args.len() != 1 {
                return if args.is_empty() {
                    Err(SlashError::MissingArgument { command: "attach" })
                } else {
                    Err(SlashError::UnexpectedArgument { command: "attach" })
                };
            }
            if args[0].trim().is_empty() {
                return Err(SlashError::MissingArgument { command: "attach" });
            }
            SlashCommand::Attach {
                path: args[0].clone(),
            }
        }
        "approve" => SlashCommand::Approve {
            id: {
                let id = args
                    .first()
                    .cloned()
                    .ok_or(SlashError::MissingArgument { command: "approve" })?;
                if id.trim().is_empty() {
                    return Err(SlashError::MissingArgument { command: "approve" });
                }
                id
            },
            decision: parse_approve(args.get(1), args.len())?,
        },
        "status" => unit_command(args, "status", SlashCommand::Status)?,
        "clear" => unit_command(args, "clear", SlashCommand::Clear)?,
        "trajectory" => unit_command(args, "trajectory", SlashCommand::Trajectory)?,
        "cancel" => unit_command(args, "cancel", SlashCommand::Cancel)?,
        "exit" => unit_command(args, "exit", SlashCommand::Exit)?,
        "worktree" => SlashCommand::Worktree {
            action: parse_worktree(args)?,
        },
        other => return Err(SlashError::UnknownCommand(other.to_owned())),
    };
    Ok(Some(parsed))
}

/// Return canonical command names beginning with `prefix`, for a tiny TUI
/// completion menu.  The leading slash is optional.
pub fn complete(prefix: &str) -> Vec<&'static str> {
    let prefix = prefix.trim_start();
    let prefix = prefix.strip_prefix('/').unwrap_or(prefix);
    let prefix = prefix.to_ascii_lowercase();
    COMMAND_SPECS
        .iter()
        .filter(|spec| {
            spec.name.starts_with(&prefix)
                || spec.aliases.iter().any(|alias| alias.starts_with(&prefix))
        })
        .map(|spec| spec.name)
        .collect()
}

/// Render a compact, terminal-friendly help response without depending on a
/// UI widget or a command-line parser. Unknown topics return None so a host
/// can show a fail-closed error.
pub fn help(topic: Option<&str>) -> Option<String> {
    match topic {
        Some(topic) => {
            let spec = spec(topic)?;
            Some(format!(
                "{} - {}\n{}",
                spec.usage,
                spec.summary,
                route_label(spec.route)
            ))
        }
        None => Some(
            COMMAND_SPECS
                .iter()
                .map(|spec| format!("{:<44} {}", spec.usage, spec.summary))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    }
}

const fn route_label(route: SlashRoute) -> &'static str {
    match route {
        SlashRoute::Local => "route: local",
        SlashRoute::Runtime => "route: runtime",
    }
}

pub(super) fn validate_controls(input: &str) -> Result<(), SlashError> {
    if input
        .chars()
        .any(|character| character != '\n' && character != '\t' && character.is_control())
    {
        return Err(SlashError::ControlCharacter);
    }
    Ok(())
}

fn unit_command(
    args: &[String],
    command: &'static str,
    value: SlashCommand,
) -> Result<SlashCommand, SlashError> {
    if args.is_empty() {
        Ok(value)
    } else {
        Err(SlashError::UnexpectedArgument { command })
    }
}

fn parse_layout(args: &[String]) -> Result<LayoutAction, SlashError> {
    let Some(action) = args.first() else {
        return Ok(LayoutAction::Show { tab: None });
    };
    let action_lower = action.to_ascii_lowercase();
    match action_lower.as_str() {
        "show" | "status" => {
            if args.len() > 2 {
                return Err(SlashError::UnexpectedLayoutArgument { action: "show" });
            }
            Ok(LayoutAction::Show {
                tab: args.get(1).map(|value| parse_tab(value)).transpose()?,
            })
        }
        "preset" | "use" | "select" => {
            if args.len() > 2 {
                return Err(SlashError::UnexpectedLayoutArgument { action: "preset" });
            }
            Ok(LayoutAction::Preset {
                tab: args.get(1).map(|value| parse_tab(value)).transpose()?,
            })
        }
        "reset" => {
            if args.len() > 2 {
                return Err(SlashError::UnexpectedLayoutArgument { action: "reset" });
            }
            let tab = match args.get(1).map(String::as_str) {
                None | Some("all") | Some("profile") => None,
                Some(value) => Some(parse_tab(value)?),
            };
            Ok(LayoutAction::Reset { tab })
        }
        "save" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedLayoutArgument { action: "save" });
            }
            Ok(LayoutAction::Save)
        }
        // A bare tab name is a convenient shorthand for `/layout preset TAB`.
        value => Ok(LayoutAction::Preset {
            tab: Some(parse_tab(value)?),
        }),
    }
}

fn parse_pane(args: &[String]) -> Result<PaneAction, SlashError> {
    let Some(action) = args.first() else {
        return Ok(PaneAction::Show);
    };
    let action_lower = action.to_ascii_lowercase();
    match action_lower.as_str() {
        "show" | "list" | "status" if args.len() == 1 => Ok(PaneAction::Show),
        "focus" | "select" | "use" => Ok(PaneAction::Focus {
            pane: required_pane_name(args, "focus")?,
        }),
        "collapse" | "hide" => Ok(PaneAction::Collapse {
            pane: required_pane_name(args, "collapse")?,
        }),
        "expand" | "show-pane" => Ok(PaneAction::Expand {
            pane: required_pane_name(args, "expand")?,
        }),
        "toggle" => Ok(PaneAction::Toggle {
            pane: required_pane_name(args, "toggle")?,
        }),
        _ => {
            if args.len() != 1 {
                return Err(SlashError::UnknownPaneAction {
                    action: action.clone(),
                });
            }
            Ok(PaneAction::Focus {
                pane: parse_pane_name(action)?,
            })
        }
    }
}

fn parse_tab(value: &str) -> Result<TabId, SlashError> {
    match value.to_ascii_lowercase().as_str() {
        "project" | "proj" => Ok(TabId::Project),
        _ => Err(SlashError::UnknownLayoutTab(value.to_owned())),
    }
}

fn required_pane_name(args: &[String], action: &'static str) -> Result<PaneId, SlashError> {
    if args.len() < 2 {
        return Err(SlashError::MissingPaneName { action });
    }
    if args.len() > 2 {
        return Err(SlashError::UnexpectedPaneArgument { action });
    }
    parse_pane_name(&args[1])
}

fn parse_pane_name(value: &str) -> Result<PaneId, SlashError> {
    let normalized = value.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    let pane = match normalized.as_str() {
        "project_conversation" | "project" | "conversation" => PaneId::ProjectConversation,
        "resources" | "resource" => PaneId::Resources,
        "goal_conversation" | "goal" => PaneId::GoalConversation,
        "gantt" | "board" => PaneId::Gantt,
        "arch" | "architecture" => PaneId::Arch,
        "execution" | "exec" => PaneId::Execution,
        "browser" | "web" => PaneId::Browser,
        "terminal" | "pty" => PaneId::Terminal,
        "learn_conversation" | "learn" => PaneId::LearnConversation,
        "learn_resources" | "source_resources" => PaneId::LearnResources,
        "learn_queue" | "queue" => PaneId::LearnQueue,
        "learn_mapping" | "mapping" => PaneId::LearnMapping,
        "evidence" => PaneId::Evidence,
        "review_conversation" | "review" => PaneId::ReviewConversation,
        "checks" | "check" => PaneId::Checks,
        "approval_queue" | "approvals" | "approval" => PaneId::ApprovalQueue,
        "diff" => PaneId::Diff,
        "session_list" | "sessions" | "session" => PaneId::SessionList,
        "session_conversation" => PaneId::SessionConversation,
        "replay_controls" | "replay" => PaneId::ReplayControls,
        "event_timeline" | "events" | "timeline" => PaneId::EventTimeline,
        _ => return Err(SlashError::UnknownPane(value.to_owned())),
    };
    Ok(pane)
}

fn parse_session(args: &[String]) -> Result<SessionAction, SlashError> {
    let Some(action) = args.first() else {
        return Ok(SessionAction::List);
    };
    let action_lower = action.to_ascii_lowercase();
    match action_lower.as_str() {
        "list" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedSessionArgument { action: "list" });
            }
            Ok(SessionAction::List)
        }
        "search" => {
            if args.len() != 2 || args[1].trim().is_empty() || args[1].len() > 256 {
                return Err(SlashError::MissingSessionPath { action: "search" });
            }
            Ok(SessionAction::Search {
                query: args[1].clone(),
            })
        }
        "agents" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedSessionArgument { action: "agents" });
            }
            Ok(SessionAction::Agents)
        }
        "inspect" => Ok(SessionAction::Inspect {
            path: required_session_path(args, "inspect")?,
        }),
        "open" => Ok(SessionAction::Open {
            path: required_session_path(args, "open")?,
        }),
        "resume-last" | "resume_last" => {
            if args.len() > 1 {
                return Err(SlashError::UnexpectedSessionArgument {
                    action: "resume-last",
                });
            }
            Ok(SessionAction::ResumeLast)
        }
        "fork" => {
            let (source, destination) = required_session_pair(args, "fork")?;
            Ok(SessionAction::Fork {
                source,
                destination,
            })
        }
        "export" => {
            let (source, destination) = required_session_pair(args, "export")?;
            Ok(SessionAction::Export {
                source,
                destination,
            })
        }
        "import" => {
            let (source, destination) = required_session_pair(args, "import")?;
            Ok(SessionAction::Import {
                source,
                destination,
            })
        }
        "migrate" => {
            let (source, destination) = required_session_pair(args, "migrate")?;
            Ok(SessionAction::Migrate {
                source,
                destination,
            })
        }
        "archive" => {
            let path = required_session_path_with_yes(args, "archive")?;
            Ok(SessionAction::Archive { path })
        }
        "unarchive" => Ok(SessionAction::Unarchive {
            path: required_session_path(args, "unarchive")?,
        }),
        "delete" => {
            let path = required_session_path_with_yes(args, "delete")?;
            Ok(SessionAction::Delete {
                path,
                confirmed: true,
            })
        }
        "retire-mailbox" | "retire_mailbox" => {
            let path = required_session_path_with_yes(args, "retire-mailbox")?;
            Ok(SessionAction::RetireMailbox {
                path,
                confirmed: true,
            })
        }
        "queue" => parse_session_queue(args),
        "gc" => parse_session_gc(args),
        _ => Err(SlashError::UnknownSessionAction {
            action: action.clone(),
        }),
    }
}

fn required_session_path_with_yes(
    args: &[String],
    action: &'static str,
) -> Result<String, SlashError> {
    if args.len() != 3 || args[2] != "--yes" {
        return if args.len() < 2 {
            Err(SlashError::MissingSessionPath { action })
        } else {
            Err(SlashError::MissingSessionConfirmation { action })
        };
    }
    if args[1].trim().is_empty() {
        return Err(SlashError::MissingSessionPath { action });
    }
    Ok(args[1].clone())
}

fn parse_session_queue(args: &[String]) -> Result<SessionAction, SlashError> {
    if args.len() < 6 {
        return Err(SlashError::MissingSessionPath { action: "queue" });
    }
    let ttl_ms = args[4]
        .parse::<u64>()
        .ok()
        .filter(|value| *value > 0 && *value <= crate::session::MAX_MAILBOX_TTL_MS)
        .ok_or(SlashError::InvalidSessionTtl)?;
    let payload_text = args[5..].join(" ");
    let payload =
        serde_json::from_str(&payload_text).map_err(|_| SlashError::InvalidSessionPayload)?;
    Ok(SessionAction::Queue {
        source: args[1].clone(),
        recipient: args[2].clone(),
        request_id: args[3].clone(),
        payload,
        ttl_ms,
    })
}

fn parse_mailbox(args: &[String]) -> Result<MailboxAction, SlashError> {
    let action = args.first().map(String::as_str).unwrap_or("list");
    match action.to_ascii_lowercase().as_str() {
        "send" if args.len() >= 5 => {
            let ttl_ms = args[3]
                .parse::<u64>()
                .ok()
                .filter(|value| *value > 0 && *value <= crate::protocol::MAX_MAILBOX_TTL_MS)
                .ok_or(SlashError::InvalidSessionTtl)?;
            Ok(MailboxAction::Send {
                recipient_session_id: args[1].clone(),
                message_id: args[2].clone(),
                ttl_ms,
                text: args[4..].join(" "),
            })
        }
        "list" if args.len() <= 3 => {
            let after_sequence = args
                .get(1)
                .map(|value| value.parse::<u64>())
                .transpose()
                .map_err(|_| SlashError::InvalidMailboxArgument { action: "list" })?
                .unwrap_or(0);
            let limit = args
                .get(2)
                .map(|value| value.parse::<u16>())
                .transpose()
                .map_err(|_| SlashError::InvalidMailboxArgument { action: "list" })?
                .unwrap_or(64);
            if limit == 0 || limit > 64 {
                return Err(SlashError::InvalidMailboxArgument { action: "list" });
            }
            Ok(MailboxAction::List {
                after_sequence,
                limit,
            })
        }
        "ack" | "acknowledge" if args.len() == 2 => Ok(MailboxAction::Acknowledge {
            message_id: args[1].clone(),
        }),
        "claim" if args.len() == 2 => Ok(MailboxAction::Claim {
            message_id: args[1].clone(),
        }),
        "complete" if (3..=4).contains(&args.len()) => {
            let outcome = match args[2].to_ascii_lowercase().as_str() {
                "succeeded" | "success" => crate::protocol::MailboxOutcome::Succeeded,
                "failed" | "failure" => crate::protocol::MailboxOutcome::Failed,
                "abandoned" | "abandon" => crate::protocol::MailboxOutcome::Abandoned,
                _ => return Err(SlashError::InvalidMailboxOutcome),
            };
            Ok(MailboxAction::Complete {
                message_id: args[1].clone(),
                outcome,
                result: args.get(3).cloned(),
            })
        }
        _ => Err(SlashError::InvalidMailboxArgument { action: "mailbox" }),
    }
}

fn parse_session_gc(args: &[String]) -> Result<SessionAction, SlashError> {
    let mut retain_newest = None;
    let mut older_than_seconds = None;
    let mut confirm = false;
    let mut index = 1;
    while index < args.len() {
        let argument = &args[index];
        if argument == "--yes" {
            if confirm {
                return Err(SlashError::UnexpectedSessionArgument { action: "gc" });
            }
            confirm = true;
            index += 1;
            continue;
        }
        if argument == "--retain-newest" || argument.starts_with("--retain-newest=") {
            if retain_newest.is_some() {
                return Err(SlashError::UnexpectedSessionArgument { action: "gc" });
            }
            let value = argument
                .strip_prefix("--retain-newest=")
                .map(str::to_owned)
                .or_else(|| args.get(index + 1).cloned())
                .ok_or(SlashError::InvalidSessionGcValue {
                    flag: "--retain-newest",
                })?;
            if argument == "--retain-newest" {
                index += 1;
            }
            let parsed = value
                .parse::<usize>()
                .ok()
                .filter(|value| *value <= MAX_SESSION_GC_RETAIN_NEWEST)
                .ok_or(SlashError::InvalidSessionGcValue {
                    flag: "--retain-newest",
                })?;
            retain_newest = Some(parsed);
            index += 1;
            continue;
        }
        if argument == "--older-than-seconds" || argument.starts_with("--older-than-seconds=") {
            if older_than_seconds.is_some() {
                return Err(SlashError::UnexpectedSessionArgument { action: "gc" });
            }
            let value = argument
                .strip_prefix("--older-than-seconds=")
                .map(str::to_owned)
                .or_else(|| args.get(index + 1).cloned())
                .ok_or(SlashError::InvalidSessionGcValue {
                    flag: "--older-than-seconds",
                })?;
            if argument == "--older-than-seconds" {
                index += 1;
            }
            let parsed = value
                .parse::<u64>()
                .ok()
                .filter(|value| *value <= MAX_SESSION_GC_AGE_SECONDS)
                .ok_or(SlashError::InvalidSessionGcValue {
                    flag: "--older-than-seconds",
                })?;
            older_than_seconds = Some(parsed);
            index += 1;
            continue;
        }
        return Err(SlashError::UnexpectedSessionArgument { action: "gc" });
    }
    let Some(retain_newest) = retain_newest else {
        return Err(SlashError::MissingSessionGcPolicy);
    };
    let Some(older_than_seconds) = older_than_seconds else {
        return Err(SlashError::MissingSessionGcPolicy);
    };
    if !confirm {
        return Err(SlashError::MissingSessionGcConfirmation);
    }
    if retain_newest == 0 && older_than_seconds == 0 {
        return Err(SlashError::MissingSessionGcPolicy);
    }
    Ok(SessionAction::Gc {
        policy: SessionGcPolicy {
            retain_newest,
            older_than_seconds,
            confirm,
        },
    })
}

fn required_session_path(args: &[String], action: &'static str) -> Result<String, SlashError> {
    if args.len() < 2 {
        return Err(SlashError::MissingSessionPath { action });
    }
    if args.len() > 2 {
        return Err(SlashError::UnexpectedSessionArgument { action });
    }
    if args[1].trim().is_empty() {
        return Err(SlashError::MissingSessionPath { action });
    }
    Ok(args[1].clone())
}

fn required_session_pair(
    args: &[String],
    action: &'static str,
) -> Result<(String, String), SlashError> {
    if args.len() < 3 {
        return Err(SlashError::MissingSessionPath { action });
    }
    if args.len() > 3 {
        return Err(SlashError::UnexpectedSessionArgument { action });
    }
    if args[1].trim().is_empty() || args[2].trim().is_empty() {
        return Err(SlashError::MissingSessionPath { action });
    }
    Ok((args[1].clone(), args[2].clone()))
}

fn parse_approve(
    value: Option<&String>,
    argument_count: usize,
) -> Result<ApproveDecision, SlashError> {
    if argument_count < 2 {
        return Err(SlashError::MissingArgument { command: "approve" });
    }
    if argument_count > 2 {
        return Err(SlashError::UnexpectedArgument { command: "approve" });
    }
    match value
        .map(String::as_str)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("once") => Ok(ApproveDecision::Once),
        Some("always") => Ok(ApproveDecision::Always),
        Some("deny") => Ok(ApproveDecision::Deny),
        _ => Err(SlashError::InvalidApproveDecision),
    }
}

pub(super) fn tokenize(input: &str) -> Result<Vec<String>, SlashError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut token_started = false;
    for character in input.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            token_started = true;
            continue;
        }
        if character == '\\' {
            escaped = true;
            token_started = true;
            continue;
        }
        if let Some(open) = quote {
            if character == open {
                quote = None;
            } else {
                current.push(character);
            }
            token_started = true;
            continue;
        }
        match character {
            '\'' | '"' => {
                quote = Some(character);
                token_started = true;
            }
            character if character.is_whitespace() => {
                if token_started {
                    tokens.push(std::mem::take(&mut current));
                    token_started = false;
                }
            }
            _ => {
                current.push(character);
                token_started = true;
            }
        }
    }
    if escaped {
        return Err(SlashError::TrailingEscape);
    }
    if quote.is_some() {
        return Err(SlashError::UnterminatedQuote);
    }
    if token_started {
        tokens.push(current);
    }
    Ok(tokens)
}

/// Public output commands share the same typed current-session owner as JSONL.
pub fn output_control(input: &str) -> Option<Result<crate::protocol::OutputAction, String>> {
    if input.split_whitespace().next() != Some("/output") {
        return None;
    }
    Some((|| {
        use crate::protocol::OutputAction as A;
        if input.len() > MAX_SLASH_INPUT_BYTES || input.contains('\0') {
            return Err("output command exceeds bounds".into());
        }
        let args = tokenize(input).map_err(|e| e.to_string())?;
        let args: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
        let action=match args.as_slice(){
            ["read",artifact,call,offset,length]=>A::Read{artifact_id:(*artifact).into(),call_id:(*call).into(),offset:offset.parse().map_err(|_|"invalid output offset")?,length:length.parse().map_err(|_|"invalid output length")?},
            ["cleanup","--yes"]=>A::Cleanup{call_id:None,confirm:true},
            ["cleanup",call,"--yes"]=>A::Cleanup{call_id:Some((*call).into()),confirm:true},
            _=>return Err("Usage: /output read <artifact-id> <call-id> <offset> <length> | /output cleanup [call-id] --yes".into()),
        };
        action.validate().map_err(|e| e.to_string())?;
        Ok(action)
    })())
}

/// Bounded tree navigation grammar; both hosts route it before prompt admission.
pub fn tree_control(input: &str) -> Option<Result<crate::protocol::TreeAction, String>> {
    if input.split_whitespace().next() != Some("/tree") {
        return None;
    }
    Some((|| {
        use crate::protocol::TreeAction as A;
        if input.len() > MAX_SLASH_INPUT_BYTES || input.contains('\0') {
            return Err("tree command exceeds bounds".into());
        }
        let args = tokenize(input).map_err(|e| e.to_string())?;
        let args: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
        let leaf = |s: &str| (s != "root").then(|| s.to_owned());
        let action = match args.as_slice() {
            [] | ["list"] => A::List { cursor: 0, limit: 32 },
            ["list", cursor] => A::List { cursor: cursor.parse().map_err(|_| "invalid tree cursor")?, limit: 32 },
            ["list", cursor, limit] => A::List { cursor: cursor.parse().map_err(|_| "invalid tree cursor")?, limit: limit.parse().map_err(|_| "invalid tree limit")? },
            ["enable"] => A::Enable {},
            ["select", id] => A::Select { leaf: leaf(id) },
            ["fork", id, destination] => A::Fork { leaf: leaf(id), destination: (*destination).into() },
            ["name", id, name] => A::Annotate { entry_id: (*id).into(), annotation: crate::session_tree::TreeAnnotation { name: Some((*name).into()), summary: None } },
            _ => return Err("Usage: /tree [list [cursor [limit]]|enable|select <entry-id|root>|fork <entry-id|root> <path>|name <entry-id> <name>]".into()),
        };
        action.validate().map_err(|e| e.to_string())?;
        Ok(action)
    })())
}

/// This control never becomes model text or an explicit local shell request.
pub fn input_queue_control(
    input: &str,
) -> Option<Result<crate::protocol::InputQueueAction, String>> {
    let input_bytes = input.len();
    let input = input.trim_start();
    let tail = input.strip_prefix("/input")?;
    if !tail.is_empty() && !tail.starts_with(char::is_whitespace) {
        return None;
    }
    Some((|| {
        use crate::{
            input_queue::{InputKind, QueueMode},
            protocol::InputQueueAction as A,
        };
        if input_bytes > MAX_SLASH_INPUT_BYTES || input.contains('\0') {
            return Err("input queue command exceeds bounds or contains NUL".into());
        }
        let (verb, rest) = tail
            .trim_start()
            .split_once(char::is_whitespace)
            .unwrap_or((tail.trim_start(), ""));
        let rest = rest.trim_start();
        let lane = |text| match text {
            "steer" => Ok(InputKind::Steer),
            "follow-up" | "follow_up" => Ok(InputKind::FollowUp),
            _ => Err("lane must be steer or follow-up".to_string()),
        };
        let action = match verb {
            "" | "list" => A::List {
                after_sequence: if rest.is_empty() {
                    None
                } else {
                    Some(
                        rest.trim()
                            .parse()
                            .map_err(|_| "list cursor must be an integer")?,
                    )
                },
                limit: 32,
            },
            "steer" | "follow-up" | "follow_up" => {
                let (id, text) = rest
                    .split_once(char::is_whitespace)
                    .ok_or("use /input steer ID TEXT or /input follow-up ID TEXT")?;
                A::Enqueue {
                    input_id: id.into(),
                    kind: lane(verb)?,
                    text: text.into(),
                }
            }
            "edit" => {
                let (id, rest) = rest
                    .split_once(char::is_whitespace)
                    .ok_or("use /input edit ID REVISION TEXT")?;
                let (revision, text) = rest
                    .trim_start()
                    .split_once(char::is_whitespace)
                    .ok_or("use /input edit ID REVISION TEXT")?;
                A::Edit {
                    input_id: id.into(),
                    expected_revision: revision
                        .parse()
                        .map_err(|_| "revision must be an integer")?,
                    text: text.into(),
                }
            }
            "cancel" => {
                if rest.split_whitespace().count() != 1 {
                    return Err("use /input cancel ID".into());
                }
                A::Cancel {
                    input_id: rest.trim().into(),
                }
            }
            "mode" => {
                let (kind, mode) = rest
                    .split_once(char::is_whitespace)
                    .ok_or("use /input mode LANE one-at-a-time|all")?;
                A::Configure {
                    kind: lane(kind)?,
                    mode: match mode.trim() {
                        "one-at-a-time" => QueueMode::OneAtATime,
                        "all" => QueueMode::All,
                        _ => return Err("mode must be one-at-a-time or all".into()),
                    },
                }
            }
            _ => return Err("use /input list|steer|follow-up|edit|cancel|mode".into()),
        };
        action.validate().map_err(|e| e.to_string())?;
        Ok(action)
    })())
}

fn validate_control_node_id(node: &str, field: &str) -> Result<String, String> {
    let trimmed = node.trim();
    if trimmed.is_empty()
        || trimmed.len() > crate::protocol::MAX_ID_BYTES
        || trimmed.chars().any(char::is_control)
        || trimmed.contains(char::is_whitespace)
    {
        return Err(format!("invalid {field}"));
    }
    Ok(trimmed.to_owned())
}

/// Host-routed 1-to-many subagent control grammar (`/agent`, alias `/subagents`).
/// Note: `/agents` remains an alias for `/session agents` in `SESSION_ALIASES`.
pub fn agent_control(input: &str) -> Option<Result<AgentControlAction, String>> {
    let trimmed = input.trim_start();
    let head = trimmed.split_whitespace().next()?;
    let lower = head.to_ascii_lowercase();
    if lower != "/agent" && lower != "/subagents" {
        return None;
    }
    Some((|| {
        if input.len() > MAX_SLASH_INPUT_BYTES || input.contains('\0') {
            return Err("agent command exceeds bounds or contains NUL".into());
        }
        let tokens = tokenize(trimmed).map_err(|e| e.to_string())?;
        let args = &tokens[1..];
        let Some(verb) = args.first() else {
            return Ok(AgentControlAction::List);
        };
        match verb.to_ascii_lowercase().as_str() {
            "list" | "ls" => {
                if args.len() > 1 {
                    return Err("Usage: /agent list".into());
                }
                Ok(AgentControlAction::List)
            }
            "status" => {
                if args.len() > 2 {
                    return Err("Usage: /agent status [node]".into());
                }
                let node = args
                    .get(1)
                    .map(|n| validate_control_node_id(n, "node"))
                    .transpose()?;
                Ok(AgentControlAction::Status { node })
            }
            "focus" | "switch" => {
                if args.len() != 2 {
                    return Err("Usage: /agent focus <node|main>".into());
                }
                Ok(AgentControlAction::Focus {
                    node: validate_control_node_id(&args[1], "node")?,
                })
            }
            "spawn" => {
                if args.len() < 3 {
                    return Err("Usage: /agent spawn <node> <prompt>".into());
                }
                let node = validate_control_node_id(&args[1], "node")?;
                let prompt = args[2..].join(" ");
                if prompt.trim().is_empty() {
                    return Err("Usage: /agent spawn <node> <prompt>".into());
                }
                Ok(AgentControlAction::Spawn { node, prompt })
            }
            "send" | "steer" => {
                if args.len() < 3 {
                    return Err("Usage: /agent send <node> <message>".into());
                }
                let node = validate_control_node_id(&args[1], "node")?;
                let text = args[2..].join(" ");
                if text.trim().is_empty() {
                    return Err("Usage: /agent send <node> <message>".into());
                }
                Ok(AgentControlAction::Send { node, text })
            }
            "approve" => {
                if args.len() < 3 {
                    return Err("Usage: /agent approve <node> once|always|deny [note]".into());
                }
                let node = validate_control_node_id(&args[1], "node")?;
                let decision = match args[2].to_ascii_lowercase().as_str() {
                    "once" | "allow" => ApproveDecision::Once,
                    "always" => ApproveDecision::Always,
                    "deny" => ApproveDecision::Deny,
                    _ => {
                        return Err(
                            "Usage: /agent approve <node> once|always|deny [note]".into(),
                        );
                    }
                };
                let note = (args.len() > 3).then(|| args[3..].join(" "));
                Ok(AgentControlAction::Approve {
                    node,
                    decision,
                    note,
                })
            }
            "cancel" | "stop" => {
                if args.len() < 2 {
                    return Err("Usage: /agent cancel <node> [reason]".into());
                }
                let node = validate_control_node_id(&args[1], "node")?;
                let reason = (args.len() > 2).then(|| args[2..].join(" "));
                Ok(AgentControlAction::Cancel { node, reason })
            }
            _ => Err(
                "Usage: /agent [list|status [node]|focus <node>|spawn <node> <prompt>|send <node> <msg>|approve <node> once|always|deny|cancel <node>]"
                    .into(),
            ),
        }
    })())
}

/// Host-routed peer-session mail control grammar (`/mail`).
pub fn mail_control(input: &str) -> Option<Result<MailControlAction, String>> {
    let trimmed = input.trim_start();
    let head = trimmed.split_whitespace().next()?;
    if !head.eq_ignore_ascii_case("/mail") {
        return None;
    }
    Some((|| {
        if input.len() > MAX_SLASH_INPUT_BYTES || input.contains('\0') {
            return Err("mail command exceeds bounds or contains NUL".into());
        }
        let tokens = tokenize(trimmed).map_err(|e| e.to_string())?;
        let args = &tokens[1..];
        let Some(verb) = args.first() else {
            return Ok(MailControlAction::List);
        };
        match verb.to_ascii_lowercase().as_str() {
            "list" | "inbox" => {
                if args.len() > 1 {
                    return Err("Usage: /mail [list|inbox]".into());
                }
                Ok(MailControlAction::List)
            }
            "sessions" | "peers" => {
                if args.len() > 1 {
                    return Err("Usage: /mail sessions".into());
                }
                Ok(MailControlAction::Sessions)
            }
            "send" => {
                if args.len() < 3 {
                    return Err("Usage: /mail send <session-id> <message>".into());
                }
                let session_id = validate_control_node_id(&args[1], "session_id")?;
                let text = args[2..].join(" ");
                if text.trim().is_empty() {
                    return Err("Usage: /mail send <session-id> <message>".into());
                }
                Ok(MailControlAction::Send { session_id, text })
            }
            "reply" => {
                if args.len() < 3 {
                    return Err("Usage: /mail reply <message-id> <message>".into());
                }
                let message_id = validate_control_node_id(&args[1], "message_id")?;
                let text = args[2..].join(" ");
                if text.trim().is_empty() {
                    return Err("Usage: /mail reply <message-id> <message>".into());
                }
                Ok(MailControlAction::Reply { message_id, text })
            }
            _ => Err(
                "Usage: /mail [list|inbox|sessions|send <session-id> <msg>|reply <msg-id> <msg>]"
                    .into(),
            ),
        }
    })())
}

/// Host-routed `/cost` command detector (takes no arguments).
pub fn cost_control(input: &str) -> Option<Result<(), String>> {
    let trimmed = input.trim();
    let head = trimmed.split_whitespace().next()?;
    if !head.eq_ignore_ascii_case("/cost") {
        return None;
    }
    if trimmed.split_whitespace().count() > 1 {
        return Some(Err("Usage: /cost".into()));
    }
    Some(Ok(()))
}

/// Host-routed `/rewind [entry_id|root]` command grammar.
pub fn rewind_control(input: &str) -> Option<Result<RewindControlAction, String>> {
    let trimmed = input.trim_start();
    let head = trimmed.split_whitespace().next()?;
    if !head.eq_ignore_ascii_case("/rewind") {
        return None;
    }
    Some((|| {
        if input.len() > MAX_SLASH_INPUT_BYTES || input.contains('\0') {
            return Err("rewind command exceeds bounds or contains NUL".into());
        }
        let tokens = tokenize(trimmed).map_err(|e| e.to_string())?;
        let args = &tokens[1..];
        match args {
            [] => Ok(RewindControlAction::Picker),
            [entry_id] => Ok(RewindControlAction::Select {
                entry_id: validate_control_node_id(entry_id, "entry_id")?,
            }),
            _ => Err("Usage: /rewind [entry-id|root]".into()),
        }
    })())
}
