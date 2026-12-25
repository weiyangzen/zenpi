//! Modular v4 `herdr × zenterm` interactive TUI (`ZPT-009`).
//!
//! Zero legacy monolith, zero legacy dual-mode toggle, zero permanent
//! bottom footer, and zero sibling-leaf SSH imports. Launching `zenpi` opens
//! the calm live Chat + Composer shell directly on frame 0.

pub mod app;
mod app_workspace;
pub mod approvals;
pub mod bento;
pub(crate) mod bootstrap;
pub mod cells;
pub mod chrome;
pub mod composer;
pub mod dag;
pub mod dashboard;
pub mod drawer;
pub mod files;
pub mod host;
pub mod inline_term;
mod jobs;
pub mod keys;
mod loop_ops;
pub mod mouse;
pub mod navigator;
pub mod overlay;
pub mod palette;
pub mod panes;
pub mod probe;
pub mod pty;
pub mod rail;
#[cfg(feature = "remote")]
pub mod remote;
pub mod sessions;
pub mod shell;
pub mod slash;
pub mod solo;
pub mod stream_commit;
pub mod terminal;
pub mod theme;
pub mod trajectory;
mod trajectory_view;
pub mod transcript;
pub mod workspace;

pub use app::{
    DEFAULT_FRAME_INTERVAL, DEFAULT_MAX_MESSAGES, DEFAULT_POLL_INTERVAL, ExternalEditToken,
    MAX_INPUT_LINES, MAX_MESSAGE_BYTES, MAX_RENDER_LINES, MAX_TUI_PROVIDER_BYTES,
    MAX_TUI_PROVIDER_EVENTS, MessageRole, ToolRunStatus, TuiAction, TuiConfig, TuiEffect, TuiError,
    TuiMessage, TuiState,
};
pub use host::{ProjectRuntimeHost, TuiInputControls, TuiPendingInputs};
pub use inline_term::{
    CrosstermInlineBackend, InlineBackend, InlineTerminal, TestInlineBackend,
    wrap_line_preserving_urls,
};
pub use keys::terminal_clipboard_sequence;
pub use loop_ops::cancel_pending_inputs_for_new_session;
pub use palette::{
    FileCompletion, FileCompletionQuery, FileCompletionResult, FileCompletionScan,
    complete_file_query,
};
#[cfg(feature = "remote")]
pub use remote::run_async_with_remote;
pub use sessions::NewSessionChoice;
pub use shell::{ShellHitState, ShellRenderOutcome, SynergyTuiShell};
pub use slash::{
    SlashDispatchAction, dispatch_reasoning_input, dispatch_slash_command, dispatch_tree_input,
    respond_tui_approval,
};
pub use solo::{SoloConfig, SoloShellState, run_solo, run_solo_with_backend};
pub use stream_commit::{
    COMPACT_TOOL_PREVIEW_LINES, MarkdownStreamCollector, render_subagent_card, render_tool_card,
    render_trajectory_card, render_user_card,
};
pub use terminal::{
    INLINE_CLEANUP_SEQ, RenderScheduler, ScreenMode, TerminalGuard, TuiHarness, run_async,
    run_async_with_harness, run_async_with_profile, validate_inline_tty, write_restore_sequences,
};
pub use trajectory::TrajectoryLevel;
pub use workspace::{
    MAX_PROJECT_CHECKPOINT_BYTES, MAX_SESSION_PANE_RECORDS, PROJECT_STYLES, ProjectIntent,
    ProjectTabMetadata, SessionPaneSnapshot, SubTab, SubTabKind,
};
