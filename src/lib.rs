//! Shared zenpi library. The binary exposes only TUI, `--solo`, and headless modes.

pub mod approval;
pub(crate) mod auth;
pub mod b3;
pub mod backend;
pub mod config;
pub mod context;
pub mod core;
pub mod dag;
pub mod error;
pub mod extension_runtime;
pub mod extensions;
pub mod governance;
pub mod headless;
#[cfg(feature = "remote")]
pub mod host_pair;
pub mod input_queue;
pub mod project_workspace;
pub mod prompt_templates;
pub mod protocol;
pub(crate) mod protocols;
pub mod providers;
pub mod pty_shell;
#[cfg(feature = "remote")]
pub mod remote;
pub mod render;
pub mod resource_loader;
pub mod resources;
pub mod runtime;
pub mod search;
pub mod security;
pub mod session;
pub mod session_tree;
pub mod skills;
pub mod slab;
pub mod slash;
pub use crate::slash::actions as slash_actions;
pub mod ssh;
pub mod synergy;
pub mod system_prompt;
pub mod tool_output;
pub mod tool_runtime;
pub mod tools;
pub mod trajectory;
pub mod tui;
pub mod usage_ledger;
pub mod view_model;
pub mod win32;
pub mod worktree;

#[cfg(unix)]
mod external_editor;
