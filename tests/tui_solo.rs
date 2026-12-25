//! ZPT-012 behavioral & golden tests for zero-workbench `zenpi --solo`.

mod support;

use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;
use support::scripted::{ScriptedBackend, text};
use tempfile::tempdir;
use zenpi::approval::ApprovalRequest;
use zenpi::core::Agent;
use zenpi::session::{LiveSessionRegistry, SessionMailbox, SessionStore, unix_time_ms};
use zenpi::synergy::agent_graph::AgentStatus;
use zenpi::synergy::bridge::{AgentPreviewSnapshot, AttentionState, BridgeLifecyclePhase};
use zenpi::synergy::subagent::SubagentThreadSnapshot;
use zenpi::synergy::tokens::{ColorDepth, ThemeMode};
use zenpi::tools::{ToolOrigin, ToolPreview, ToolSideEffect};
use zenpi::tui::approvals::{ApprovalOption, ApprovalStage, ApprovalUiAction};
use zenpi::tui::composer::{BusyState, ComposerState};
use zenpi::tui::inline_term::TestInlineBackend;
use zenpi::tui::solo::view::{
    RewindEntry, SOLO_APPROVAL_MIN_ROWS, SoloFooterData, SoloKeyAction, ThreadFocus,
    detect_git_branch_dirty,
};
use zenpi::tui::solo::{SoloConfig, SoloShellState, run_solo_with_backend};
use zenpi::tui::theme::TuiTheme;

fn press(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, mods)
}

fn type_line(tx: &mpsc::Sender<Event>, line: &str) {
    for ch in line.chars() {
        tx.send(Event::Key(press(KeyCode::Char(ch), KeyModifiers::NONE)))
            .unwrap();
    }
    tx.send(Event::Key(press(KeyCode::Enter, KeyModifiers::NONE)))
        .unwrap();
}

fn buf_rows(buf: &Buffer, area: Rect) -> Vec<String> {
    (area.y..area.bottom())
        .map(|y| {
            (area.x..area.right())
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

fn assert_no_alt_or_mouse_escapes(raw: &str) {
    for seq in [
        "\x1b[?1049h",
        "\x1b[?1049l",
        "\x1b[?1000h",
        "\x1b[?1002h",
        "\x1b[?1003h",
        "\x1b[?1006h",
        "\x1b[?1000l",
        "\x1b[?1002l",
        "\x1b[?1003l",
        "\x1b[?1006l",
    ] {
        assert!(
            !raw.contains(seq),
            "forbidden escape {seq:?} found in --solo output"
        );
    }
}

fn sample_approval(id: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        turn_id: "turn-1".into(),
        call_id: "call-1".into(),
        tool: "write_file".into(),
        side_effect: ToolSideEffect::WorkspaceWrite,
        origin: ToolOrigin::AgentTool,
        arguments: json!({"path": "src/main.rs"}),
        preview: Some(ToolPreview::Diff {
            path: "src/main.rs".into(),
            patch: "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-old\n+new\n".into(),
            changed: true,
            truncated: false,
            before_bytes: 4,
            after_bytes: 4,
            source_sha256: "0".repeat(64),
        }),
        policy_digest: None,
        lease_id: None,
    }
}

fn worker_snap(
    id: &str,
    status: AgentStatus,
    pending: Option<ApprovalRequest>,
) -> SubagentThreadSnapshot {
    SubagentThreadSnapshot {
        preview: AgentPreviewSnapshot {
            agent_id: id.into(),
            phase: BridgeLifecyclePhase::Streaming,
            status,
            attention: AttentionState::Working,
            last_sequence: 1,
            active_turn_id: Some(format!("{id}-t1")),
            recent_lines: vec!["working".into()],
            pending_approval: None,
            updated_ms: 1,
        },
        pending_request: pending,
        spawn_order: 1,
        unread_events: 1,
        last_usage: None,
        comm_ring_bytes: 0,
    }
}

#[test]
fn busy_state_with_hint_overrides_hairline_without_affecting_tui_default() {
    let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
    let area = Rect::new(0, 0, 72, 3);

    // Default --mode tui preserves "Ctrl-C" hint.
    let mut tui_comp = ComposerState::new("tui");
    tui_comp.set_busy(Some(BusyState::thinking(4)));
    let mut buf = Buffer::empty(area);
    tui_comp.render(area, &theme, true, &mut buf);
    let tui_top = buf_rows(&buf, area)[0].clone();
    assert!(
        tui_top.contains("Ctrl-C"),
        "default TUI hairline lost Ctrl-C: {tui_top}"
    );

    // Solo overrides hairline hint to "esc" with zero vertical height jitter.
    let mut solo_comp = ComposerState::new("solo");
    let idle_h = solo_comp.desired_height(area.width);
    solo_comp.set_busy(Some(BusyState::thinking(4).with_hint("esc")));
    assert_eq!(solo_comp.desired_height(area.width), idle_h);
    let mut buf2 = Buffer::empty(area);
    solo_comp.render(area, &theme, true, &mut buf2);
    let solo_top = buf_rows(&buf2, area)[0].clone();
    assert!(
        solo_top.contains("esc"),
        "solo hairline missing esc: {solo_top}"
    );
    assert!(
        !solo_top.contains("Ctrl-C"),
        "solo hairline leaked Ctrl-C: {solo_top}"
    );
}

#[test]
fn footer_format_zero_row_strip_and_conditional_row2_golden() {
    let mut st = SoloShellState::new("~/repo/zenpi", "gpt-5.4", true);
    st.footer = SoloFooterData {
        cwd_display: "~/repo/zenpi".into(),
        git_branch: Some("main".into()),
        git_dirty: true,
        input_tokens: 12_400,
        output_tokens: 1_500,
        cache_read_tokens: 4_200,
        cost_usd: 0.042,
        context_percent: Some(18),
        model: "gpt-5.4".into(),
        reasoning_effort: Some("high".into()),
    };

    let line = st.footer.format_line(true);
    assert_eq!(
        line,
        "~/repo/zenpi (main*) · ↑12.4k ↓1.5k R4.2k $0.042 18% · gpt-5.4 • high"
    );
    let ascii = st.footer.format_line(false);
    assert!(ascii.contains("in:12.4k out:1.5k") && ascii.contains("gpt-5.4 / high"));

    // 0-row agent strip when threads == 1 && unread_mail == 0.
    assert!(!st.show_agent_strip());
    let single_h = st.desired_viewport_height(80, 24);
    let area = Rect::new(0, 0, 80, single_h);
    let mut buf = Buffer::empty(area);
    st.render_viewport(area, &mut buf);
    let rows = buf_rows(&buf, area);
    assert!(rows.last().unwrap().contains("~/repo/zenpi (main*)"));
    assert!(!rows.iter().any(|r| r.contains("[main]")));

    // Row 2 appears when a worker or unread mail exists.
    st.sync_workers(&[worker_snap(
        "worker-1",
        AgentStatus::WaitingApproval,
        Some(sample_approval("req-w1")),
    )]);
    st.unread_mail = 2;
    assert!(st.show_agent_strip());
    assert_eq!(st.desired_viewport_height(80, 24), single_h + 1);
    let area2 = Rect::new(0, 0, 80, single_h + 1);
    let mut buf2 = Buffer::empty(area2);
    st.render_viewport(area2, &mut buf2);
    let rows2 = buf_rows(&buf2, area2);
    let strip = rows2.last().unwrap();
    assert!(strip.contains("[main]"), "missing [main]: {strip}");
    assert!(strip.contains("worker-1"), "missing worker-1: {strip}");
    assert!(
        strip.contains("!1"),
        "missing pending approval count !1: {strip}"
    );
    assert!(strip.contains("| mail: 2"), "missing mail badge: {strip}");
}

#[test]
fn pre_composer_key_intercepts_and_single_agent_alt_fallback() {
    let mut st = SoloShellState::new("~/work", "gpt-5", true);

    // Single-agent: Alt+b / Alt+Left fall back to composer word jump (no FocusChanged).
    st.composer.set_text_and_cursor("alpha beta".into(), 10);
    let act = st.handle_key(press(KeyCode::Char('b'), KeyModifiers::ALT));
    assert!(!matches!(act, SoloKeyAction::FocusChanged(_)));
    assert!(st.composer.cursor_byte() < 10);

    // Multi-agent: Alt+Right / Alt+f / Alt+Left / Alt+b cycle threads.
    st.sync_workers(&[
        worker_snap("w1", AgentStatus::Running, None),
        worker_snap("w2", AgentStatus::Idle, None),
    ]);
    assert_eq!(
        st.handle_key(press(KeyCode::Right, KeyModifiers::ALT)),
        SoloKeyAction::FocusChanged(ThreadFocus::Worker("w1".into()))
    );
    assert_eq!(
        st.handle_key(press(KeyCode::Char('f'), KeyModifiers::ALT)),
        SoloKeyAction::FocusChanged(ThreadFocus::Worker("w2".into()))
    );
    assert_eq!(
        st.handle_key(press(KeyCode::Char('b'), KeyModifiers::ALT)),
        SoloKeyAction::FocusChanged(ThreadFocus::Worker("w1".into()))
    );
    assert_eq!(
        st.handle_key(press(KeyCode::Left, KeyModifiers::ALT)),
        SoloKeyAction::FocusChanged(ThreadFocus::Main)
    );

    // Busy: Alt+Enter queues follow-up; Alt+Up recalls it; Esc cancels.
    st.set_busy(true, "thinking");
    st.composer
        .set_text_and_cursor("run clippy next".into(), 15);
    assert_eq!(
        st.handle_key(press(KeyCode::Enter, KeyModifiers::ALT)),
        SoloKeyAction::QueueFollowUp("run clippy next".into())
    );
    assert_eq!(st.queued_followups.len(), 1);
    assert!(st.composer.text().is_empty());

    assert_eq!(
        st.handle_key(press(KeyCode::Up, KeyModifiers::ALT)),
        SoloKeyAction::Redraw
    );
    assert!(st.queued_followups.is_empty());
    assert_eq!(st.composer.text(), "run clippy next");

    assert_eq!(
        st.handle_key(press(KeyCode::Esc, KeyModifiers::NONE)),
        SoloKeyAction::CancelActive
    );

    // Idle: Esc Esc opens rewind picker; Up/Down/Enter selects branch.
    st.set_busy(false, "");
    assert_eq!(
        st.handle_key(press(KeyCode::Esc, KeyModifiers::NONE)),
        SoloKeyAction::Redraw
    );
    assert_eq!(
        st.handle_key(press(KeyCode::Esc, KeyModifiers::NONE)),
        SoloKeyAction::OpenRewindPicker
    );
    st.open_rewind_picker(vec![
        RewindEntry {
            entry_id: "root".into(),
            label: "Start".into(),
            active: false,
        },
        RewindEntry {
            entry_id: "e1".into(),
            label: "Turn 1".into(),
            active: true,
        },
    ]);
    assert_eq!(
        st.handle_key(press(KeyCode::Up, KeyModifiers::NONE)),
        SoloKeyAction::Redraw
    );
    assert_eq!(
        st.handle_key(press(KeyCode::Enter, KeyModifiers::NONE)),
        SoloKeyAction::RewindSelect("root".into())
    );

    // Ctrl-O toggles tool previews; BackTab cycles reasoning; Ctrl-G opens external editor.
    assert!(!st.expand_tools);
    st.handle_key(press(KeyCode::Char('o'), KeyModifiers::CONTROL));
    assert!(st.expand_tools);
    assert_eq!(
        st.handle_key(press(KeyCode::BackTab, KeyModifiers::SHIFT)),
        SoloKeyAction::CycleReasoning
    );
    assert_eq!(
        st.handle_key(press(KeyCode::Char('g'), KeyModifiers::CONTROL)),
        SoloKeyAction::OpenExternalEditor
    );
}

#[test]
fn palette_and_inline_approval_reserve_viewport_height_and_enforce_fail_closed_security() {
    let mut st = SoloShellState::new("~/repo", "gpt-5", true);
    let base_h = st.desired_viewport_height(80, 30);

    // Palette height reservation (>= items + 2) and non-dimmed rendering.
    st.palette.open_slash("ag");
    let items = st.palette.items().len() as u16;
    assert!(items > 0);
    let pal_h = st.desired_viewport_height(80, 30);
    assert!(pal_h >= base_h + items.min(8) + 2);
    let area = Rect::new(0, 0, 80, pal_h);
    let mut buf = Buffer::empty(area);
    st.render_viewport(area, &mut buf);
    assert!(buf_rows(&buf, area).iter().any(|r| r.contains("Commands")));
    st.palette.close();

    // Inline approval reserves >= SOLO_APPROVAL_MIN_ROWS (10), default-deny, ConfirmRemember, stale_preview.
    let req = sample_approval("req-sec-1");
    st.push_approval(&req, Some("worker-1".into()));
    assert_eq!(st.active_approval_owner().as_deref(), Some("worker-1"));
    let ap_h = st.desired_viewport_height(80, 30);
    assert!(ap_h >= base_h + SOLO_APPROVAL_MIN_ROWS);
    assert_eq!(st.approvals.selected_option(), ApprovalOption::Deny);
    let ap_area = Rect::new(0, 0, 80, ap_h);
    let mut ap_buf = Buffer::empty(ap_area);
    st.render_viewport(ap_area, &mut ap_buf);
    let rendered = buf_rows(&ap_buf, ap_area).join("\n");
    assert!(rendered.contains("write_file") && rendered.contains("y/n · esc"));

    // Pressing '2' (ApproveRemember) enters 2-step ConfirmRemember instead of granting immediately.
    let act1 = st.handle_key(press(KeyCode::Char('2'), KeyModifiers::NONE));
    assert_eq!(act1, SoloKeyAction::Redraw);
    assert_eq!(st.approvals.stage(), ApprovalStage::ConfirmRemember);

    // Confirming 'y' emits ApproveRemember targeted at worker-1.
    let act2 = st.handle_key(press(KeyCode::Char('y'), KeyModifiers::NONE));
    assert!(matches!(
        act2,
        SoloKeyAction::ApprovalAction(
            Some(ref w),
            ApprovalUiAction::ApproveRemember { ref request_id, .. }
        ) if w == "worker-1" && request_id == "req-sec-1"
    ));

    // Stale preview stays fail-closed on Deny, blocks 'y' approval (focuses RefreshStale),
    // and Enter emits RefreshStale.
    st.approvals.mark_stale("req-sec-1");
    assert_eq!(st.approvals.selected_option(), ApprovalOption::Deny);
    let act3 = st.handle_key(press(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(act3, SoloKeyAction::Redraw);
    assert_eq!(st.approvals.selected_option(), ApprovalOption::RefreshStale);
    let act4 = st.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(
        act4,
        SoloKeyAction::ApprovalAction(_, ApprovalUiAction::RefreshStale { .. })
    ));
}

#[test]
fn detect_git_branch_dirty_reports_branch_and_dirty_state() {
    let dir = tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    assert!(run(&["init", "-b", "solo-test"]).status.success());
    assert!(
        run(&["config", "user.email", "test@example.com"])
            .status
            .success()
    );
    assert!(run(&["config", "user.name", "Test"]).status.success());
    std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    assert!(run(&["add", "a.txt"]).status.success());
    assert!(run(&["commit", "-m", "init"]).status.success());

    let (br, dirty) = detect_git_branch_dirty(dir.path());
    assert_eq!(br.as_deref(), Some("solo-test"));
    assert!(!dirty);

    std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
    let (br2, dirty2) = detect_git_branch_dirty(dir.path());
    assert_eq!(br2.as_deref(), Some("solo-test"));
    assert!(dirty2);
}

#[test]
fn run_solo_with_backend_streams_markdown_handles_slash_mail_rewind_and_zero_alt_mouse() {
    let dir = tempdir().unwrap();
    let session_path = dir.path().join("solo-session.jsonl");
    let store = SessionStore::open(&session_path).unwrap();
    let sid = store.session_id().to_owned();

    // Seed an unread mailbox message from a peer session before startup so 1-stat/s poll detects it.
    let peer_path = dir.path().join("peer.jsonl");
    let peer_store = SessionStore::open(&peer_path).unwrap();
    let _ = LiveSessionRegistry::default().register(
        peer_store.session_id(),
        1,
        dir.path().display().to_string(),
        unix_time_ms(),
    );
    let mb = SessionMailbox::open(&session_path).unwrap();
    mb.enqueue(
        &peer_store,
        "req-mail-1",
        json!({"text": "peer ping"}),
        60_000,
        unix_time_ms(),
    )
    .unwrap();

    let backend = ScriptedBackend::new([text("Hello from **solo**!\n```rust\nfn hi() {}\n```\n")]);
    let agent = Agent::new(store, Box::new(backend));

    let (tx, rx) = mpsc::channel();
    let driver = std::thread::spawn(move || {
        type_line(&tx, "say hi");
        std::thread::sleep(Duration::from_millis(220));
        type_line(&tx, "/cost");
        type_line(&tx, "/trajectory");
        type_line(&tx, "/agent list");
        type_line(&tx, "/mail");
        type_line(&tx, "/dashboard");
        type_line(&tx, "/rewind root");
        std::thread::sleep(Duration::from_millis(120));
        tx.send(Event::Key(press(KeyCode::Char('d'), KeyModifiers::CONTROL)))
            .unwrap();
    });

    let cfg = SoloConfig {
        unicode: true,
        cwd: dir.path().to_path_buf(),
    };
    let start = Instant::now();
    let (state, term) =
        run_solo_with_backend(agent, cfg, TestInlineBackend::new(80, 24), rx).unwrap();
    driver.join().unwrap();
    assert!(start.elapsed() < Duration::from_secs(10));

    let raw = term.backend().raw_output();
    assert_no_alt_or_mouse_escapes(&raw);

    let all_history = term
        .backend()
        .scrollback()
        .iter()
        .chain(term.backend().screen_lines().iter())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        all_history.matches("Hello from solo!").count(),
        1,
        "streamed reply must commit exactly once:\n{all_history}"
    );
    assert!(
        all_history.contains("cost"),
        "missing /cost card:\n{all_history}"
    );
    assert!(
        all_history.contains("trajectory"),
        "missing /trajectory card:\n{all_history}"
    );
    assert!(
        all_history.contains("no child subagents"),
        "missing /agent list card:\n{all_history}"
    );
    assert!(
        all_history.contains("mail"),
        "missing /mail card:\n{all_history}"
    );
    assert!(
        all_history.contains("rewound to root"),
        "missing /rewind confirmation:\n{all_history}"
    );
    assert_eq!(
        state.unread_mail, 1,
        "expected 1 unread queued mailbox message for {sid}"
    );
}
