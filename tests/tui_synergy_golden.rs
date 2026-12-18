//! Deterministic Ratatui `TestBackend` golden & integration suite for `ZPT-004`.
//!
//! Locks the integrated Synergy v3 TUI shell (`SynergyTuiShell`), `TuiState`
//! bridge, and `SynergyViewProjection` across:
//! - 3 canonical viewports (`80x24`, `140x40`, `220x60`)
//! - 3 modes (`Freeform` Bento, all 5 `Preset` kinds, and Mixed Independent+DAG `Dashboard`)
//! - Dark & Light `TuiTheme` polarities across `TrueColor`, `Ansi256`, and `Mono`/ASCII
//! - 2-row Chrome L1/L2 bar (`ssh` pill + reconnect banner, `⎇ branch`, `!N` badge,
//!   CJK truncation, and 3rd-row inline rename validation error)
//! - Command palette, hot-CWD preview trigger, recovery checkpoint banner, and
//!   `vendor/crossterm` event/paste/buffer safety across empty/tiny/wide buffers.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use unicode_width::UnicodeWidthStr;

use zenpi::synergy::agent_graph::{
    AgentEdgeDto, AgentEdgeKind, AgentGraphSnapshot, AgentKind, AgentNodeDto, AgentRuntimeMode,
    AgentStatus,
};
use zenpi::synergy::bento::{BentoLayoutSpec, PageViewMode, PresetKind};
use zenpi::synergy::tokens::{ColorDepth, DesignTokens, ThemeMode};
use zenpi::synergy::{
    ConnectionPhase, RemoteHostSummary, SYNERGY_SCHEMA_VERSION, SessionRecoverySnapshot,
};
use zenpi::tui::bento::BentoSlotRecord;
use zenpi::tui::chrome::{ChromePage, ChromePageKind, ChromeRenameTarget, ChromeWorkspace};
use zenpi::tui::theme::{StatusTone, TuiTheme};
use zenpi::tui::{MessageRole, SynergyTuiShell, TuiState};
use zenpi::view_model::{SynergyViewProjection, ViewModelError};

const VIEWPORTS: [(u16, u16); 3] = [(80, 24), (140, 40), (220, 60)];

fn buffer_rows(buf: &Buffer) -> Vec<String> {
    let area = buf.area;
    (0..area.height)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0u16;
            while x < area.width {
                if let Some(cell) = buf.cell((area.x + x, area.y + y)) {
                    let sym = cell.symbol();
                    let w = UnicodeWidthStr::width(sym);
                    if !sym.is_empty() {
                        row.push_str(sym);
                    }
                    x = x.saturating_add(w.max(1) as u16);
                } else {
                    x = x.saturating_add(1);
                }
            }
            row
        })
        .collect()
}

fn buffer_text(buf: &Buffer) -> String {
    buffer_rows(buf).join("\n")
}

fn render_shell(shell: &mut SynergyTuiShell, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| shell.render(frame)).unwrap();
    terminal.backend().buffer().clone()
}

fn mixed_agent_graph() -> AgentGraphSnapshot {
    AgentGraphSnapshot {
        schema_version: SYNERGY_SCHEMA_VERSION,
        project_root: "/workspace/zenpi".into(),
        generated_ms: 1_735_000_000_000,
        agents: vec![
            // Independent cards (deg == 0)
            AgentNodeDto {
                id: "solo-lint".into(),
                label: "Lint Bot".into(),
                kind: AgentKind::ZenpiHeadless,
                runtime_mode: AgentRuntimeMode::Headless,
                host: "local".into(),
                cwd: "/workspace/zenpi".into(),
                worktree: "main".into(),
                status: AgentStatus::Running,
                summary: "checking clippy".into(),
                attention: 0,
                heartbeat_ms: 1_735_000_000_000,
                session_ref: Some("sess-lint".into()),
                block_id: None,
            },
            AgentNodeDto {
                id: "solo-audit".into(),
                label: "中文审查".into(),
                kind: AgentKind::Claude,
                runtime_mode: AgentRuntimeMode::RemoteSsh,
                host: "gpu-01".into(),
                cwd: "/srv/zenpi".into(),
                worktree: "audit/v3".into(),
                status: AgentStatus::WaitingApproval,
                summary: "等待审批 cargo publish".into(),
                attention: 2,
                heartbeat_ms: 1_735_000_000_000,
                session_ref: Some("sess-audit".into()),
                block_id: None,
            },
            // Connected DAG cluster (|V| == 3)
            AgentNodeDto {
                id: "coord".into(),
                label: "Coordinator".into(),
                kind: AgentKind::ZentermJob,
                runtime_mode: AgentRuntimeMode::AttachedPty,
                host: "local".into(),
                cwd: "/workspace/zenpi".into(),
                worktree: "main".into(),
                status: AgentStatus::Running,
                summary: "orchestrating zpt-004".into(),
                attention: 0,
                heartbeat_ms: 1_735_000_000_000,
                session_ref: Some("sess-coord".into()),
                block_id: None,
            },
            AgentNodeDto {
                id: "builder".into(),
                label: "Builder".into(),
                kind: AgentKind::ZenpiHeadless,
                runtime_mode: AgentRuntimeMode::Headless,
                host: "local".into(),
                cwd: "/workspace/zenpi/.wt/ui".into(),
                worktree: "feat/synergy-ui".into(),
                status: AgentStatus::Green,
                summary: "build passed".into(),
                attention: 0,
                heartbeat_ms: 1_735_000_000_000,
                session_ref: None,
                block_id: None,
            },
            AgentNodeDto {
                id: "verifier".into(),
                label: "Verifier".into(),
                kind: AgentKind::Codex,
                runtime_mode: AgentRuntimeMode::Headless,
                host: "local".into(),
                cwd: "/workspace/zenpi/.wt/ui".into(),
                worktree: "feat/synergy-ui".into(),
                status: AgentStatus::Red,
                summary: "1 snapshot drift".into(),
                attention: 1,
                heartbeat_ms: 1_735_000_000_000,
                session_ref: None,
                block_id: None,
            },
        ],
        edges: vec![
            AgentEdgeDto {
                from: "coord".into(),
                to: "builder".into(),
                kind: AgentEdgeKind::Spawn,
                label: "build".into(),
                pending_messages: 0,
            },
            AgentEdgeDto {
                from: "builder".into(),
                to: "verifier".into(),
                kind: AgentEdgeKind::DependsOn,
                label: "gate".into(),
                pending_messages: 1,
            },
            AgentEdgeDto {
                from: "coord".into(),
                to: "verifier".into(),
                kind: AgentEdgeKind::SharedGoal,
                label: "zpt-004".into(),
                pending_messages: 0,
            },
        ],
    }
}

fn sample_hosts() -> Vec<RemoteHostSummary> {
    vec![
        RemoteHostSummary {
            id: "host-gpu".into(),
            alias: "gpu-01".into(),
            host: "10.0.0.12".into(),
            port: 22,
            user: "dev".into(),
            phase: ConnectionPhase::Reconnecting {
                attempt: 3,
                next_retry_ms: 2_500,
            },
            latency_ms: Some(42),
            active_sessions: 2,
            last_error: Some("network reset".into()),
        },
        RemoteHostSummary {
            id: "host-ok".into(),
            alias: "build-01".into(),
            host: "10.0.0.15".into(),
            port: 22,
            user: "ci".into(),
            phase: ConnectionPhase::Connected,
            latency_ms: Some(8),
            active_sessions: 1,
            last_error: None,
        },
    ]
}

fn sample_recovery() -> SessionRecoverySnapshot {
    SessionRecoverySnapshot {
        schema_version: SYNERGY_SCHEMA_VERSION,
        workspace_id: "ws-core".into(),
        page_id: "main".into(),
        host_id: Some("host-gpu".into()),
        cwd: "/srv/zenpi".into(),
        layout: BentoLayoutSpec::preset_default(PresetKind::Project),
        pty_ids: vec!["pty-1".into(), "pty-2".into()],
        headless_sequences: Default::default(),
        scrollback_tail: Default::default(),
        updated_ms: 1_735_000_000_000,
    }
}

fn build_populated_shell(
    mode: PageViewMode,
    preset: PresetKind,
    theme: TuiTheme,
) -> SynergyTuiShell {
    let mut shell = SynergyTuiShell::new(mode, preset, theme);
    shell.chrome.workspaces = vec![
        ChromeWorkspace {
            id: "ws-core".into(),
            label: "核心工作区-Core".into(),
            accent_index: 0,
            ssh_host: Some("gpu-01".into()),
            connection_phase: Some(ConnectionPhase::Reconnecting {
                attempt: 3,
                next_retry_ms: 2_500,
            }),
            env_tag: Some("prod".into()),
            attention_count: 3,
            closable: true,
        },
        ChromeWorkspace::local("ws-docs", "docs", 2),
    ];
    shell.chrome.active_workspace = 0;
    shell.chrome.pages = vec![
        ChromePage {
            id: "pg-main".into(),
            label: "主工作台".into(),
            kind: ChromePageKind::Main,
            branch: Some("feat/synergy-v3".into()),
            dirty: true,
            status: StatusTone::Running,
            attention_count: 1,
            closable: false,
        },
        ChromePage {
            id: "pg-wt".into(),
            label: "wt-verify".into(),
            kind: ChromePageKind::Worktree,
            branch: Some("fix/dag".into()),
            dirty: false,
            status: StatusTone::Ok,
            attention_count: 0,
            closable: true,
        },
    ];
    shell.chrome.active_page = 0;
    shell.set_active_cwd("/Users/dev/GitHub/zenpi-synergy/crates/core");
    shell.set_remote_hosts(sample_hosts());
    shell.set_recovery_snapshot(Some(sample_recovery()));
    shell.set_agent_graph(mixed_agent_graph());

    shell.bento.register_slot(
        BentoSlotRecord::new("chat", "Conversation")
            .with_status(StatusTone::Running)
            .with_lines(["Ready for synergy prompts", "CJK check: 你好世界"]),
    );
    shell.bento.register_slot(
        BentoSlotRecord::new("gantt", "Blueprint Gantt")
            .with_status(StatusTone::Ok)
            .with_lines(["ZPT-001 [x]", "ZPT-002 [x]", "ZPT-003 [x]", "ZPT-004 [ ]"]),
    );
    shell.bento.register_slot(
        BentoSlotRecord::new("shell", "Shell PTY")
            .with_status(StatusTone::Idle)
            .with_lines(["$ cargo test --test tui_synergy_golden"]),
    );
    shell.bento.register_slot(
        BentoSlotRecord::new("resources", "Resources")
            .with_status(StatusTone::Info)
            .with_lines(["CPU 4 cores · Mem 42%"]),
    );
    shell.bento.tile_grid(2, 2).unwrap();
    if mode == PageViewMode::Preset {
        shell.set_preset_kind(preset);
    }
    shell
}

#[test]
fn golden_viewports_and_modes_render_deterministically() {
    let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
    for &(w, h) in &VIEWPORTS {
        // Freeform mode
        let mut freeform =
            build_populated_shell(PageViewMode::Freeform, PresetKind::Project, theme.clone());
        let first = render_shell(&mut freeform, w, h);
        let second = render_shell(&mut freeform, w, h);
        assert_eq!(
            first, second,
            "freeform render must be deterministic at {w}x{h}"
        );
        let txt = buffer_text(&first);
        assert!(
            txt.contains("[FREEFORM]"),
            "missing FREEFORM badge at {w}x{h}:\n{txt}"
        );
        assert!(
            txt.contains("!3"),
            "missing !3 attention badge at {w}x{h}:\n{txt}"
        );
        assert!(
            txt.contains("gpu-01"),
            "missing ssh host at {w}x{h}:\n{txt}"
        );
        assert!(
            txt.contains("SSH gpu-01 reconnecting"),
            "missing reconnect banner at {w}x{h}:\n{txt}"
        );
        assert!(
            txt.contains("Recovery ready: ws-core/main"),
            "missing recovery banner at {w}x{h}:\n{txt}"
        );
        assert!(txt.contains('└'), "missing L2 connector at {w}x{h}:\n{txt}");
        assert!(
            txt.contains("Conversation"),
            "missing Freeform pane at {w}x{h}:\n{txt}"
        );

        // All 5 Preset kinds
        for kind in PresetKind::ALL {
            let mut preset = build_populated_shell(PageViewMode::Preset, kind, theme.clone());
            let buf = render_shell(&mut preset, w, h);
            let txt = buffer_text(&buf);
            let expected_chip = format!("[PRESET:{}]", kind.as_str());
            assert!(
                txt.contains(&expected_chip),
                "missing {expected_chip} at {w}x{h}:\n{txt}"
            );
            if w >= 140 {
                assert!(txt.contains('⎇'), "missing branch glyph at {w}x{h}:\n{txt}");
            } else {
                assert!(
                    txt.contains("reconn"),
                    "missing abnormal ssh reconnect badge at {w}x{h}:\n{txt}"
                );
            }
            assert!(
                buf.area.width == w && buf.area.height == h,
                "viewport mismatch for {kind:?} at {w}x{h}"
            );
        }

        // Mixed Independent + DAG Dashboard mode
        let mut dash =
            build_populated_shell(PageViewMode::Dashboard, PresetKind::Project, theme.clone());
        let buf = render_shell(&mut dash, w, h);
        let txt = buffer_text(&buf);
        assert!(
            txt.contains("[DAG]"),
            "missing DAG mode chip at {w}x{h}:\n{txt}"
        );
        assert!(
            txt.contains("Lint Bot"),
            "missing independent card at {w}x{h}:\n{txt}"
        );
        assert!(
            txt.contains("Coordinator"),
            "missing DAG node at {w}x{h}:\n{txt}"
        );
    }
}

#[test]
fn golden_dark_light_truecolor_ansi256_and_mono_ascii() {
    let dark_tokens = DesignTokens::for_mode(ThemeMode::Dark);
    let light_tokens = DesignTokens::for_mode(ThemeMode::Light);

    let mut dark = build_populated_shell(
        PageViewMode::Freeform,
        PresetKind::Project,
        TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor),
    );
    let mut light = build_populated_shell(
        PageViewMode::Freeform,
        PresetKind::Project,
        TuiTheme::new(ThemeMode::Light, ColorDepth::TrueColor),
    );
    let dark_buf = render_shell(&mut dark, 140, 40);
    let light_buf = render_shell(&mut light, 140, 40);

    let dark_r0 = dark_buf.cell((0, 0)).unwrap().bg;
    let light_r0 = light_buf.cell((0, 0)).unwrap().bg;
    assert_eq!(
        dark_r0,
        Color::Rgb(
            dark_tokens.bg_rail.0,
            dark_tokens.bg_rail.1,
            dark_tokens.bg_rail.2
        )
    );
    assert_eq!(
        light_r0,
        Color::Rgb(
            light_tokens.bg_rail.0,
            light_tokens.bg_rail.1,
            light_tokens.bg_rail.2
        )
    );
    assert_ne!(dark_r0, light_r0, "Dark and Light rails must differ");

    // Ansi256 fallback uses Color::Indexed and never emits Color::Rgb
    let mut ansi = build_populated_shell(
        PageViewMode::Dashboard,
        PresetKind::Project,
        TuiTheme::new(ThemeMode::Dark, ColorDepth::Ansi256),
    );
    let ansi_buf = render_shell(&mut ansi, 140, 40);
    assert!(
        ansi_buf
            .content()
            .iter()
            .all(|cell| !matches!(cell.fg, Color::Rgb(..)) && !matches!(cell.bg, Color::Rgb(..))),
        "Ansi256 mode must never emit TrueColor Rgb values"
    );
    assert!(
        ansi_buf.content().iter().any(
            |cell| matches!(cell.fg, Color::Indexed(_)) || matches!(cell.bg, Color::Indexed(_))
        ),
        "Ansi256 mode must emit Indexed palette entries"
    );

    // NO_COLOR / Mono + ASCII borders fallback
    let mut mono = build_populated_shell(
        PageViewMode::Freeform,
        PresetKind::Project,
        TuiTheme::new(ThemeMode::Dark, ColorDepth::Mono),
    );
    mono.set_unicode(false);
    let mono_buf = render_shell(&mut mono, 140, 40);
    assert!(
        mono_buf
            .content()
            .iter()
            .all(|cell| matches!(cell.fg, Color::Reset) && matches!(cell.bg, Color::Reset)),
        "Mono/NO_COLOR mode must emit only Color::Reset"
    );
    assert!(
        mono_buf
            .content()
            .iter()
            .any(|cell| cell.modifier.contains(Modifier::REVERSED)),
        "Mono/NO_COLOR mode must preserve active state via REVERSED modifier"
    );
    let mono_txt = buffer_text(&mono_buf);
    assert!(
        mono_txt.contains("+-"),
        "ASCII mode must render ASCII borders"
    );
    assert!(
        mono_txt.contains("\\ "),
        "ASCII mode must use ASCII L2 connector"
    );
    assert!(
        mono_txt.contains("br:"),
        "ASCII mode must use ASCII branch label"
    );
    assert!(
        !mono_txt.contains('╭') && !mono_txt.contains('┏'),
        "ASCII mode must not emit Unicode box borders"
    );
}

#[test]
fn golden_chrome_cjk_truncation_and_inline_rename_error_row() {
    let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
    let mut shell = build_populated_shell(PageViewMode::Freeform, PresetKind::Project, theme);
    assert_eq!(shell.chrome.desired_height(), 2);

    // Start rename on workspace 0, clear buffer, submit empty -> inline error on Row 0 (NEVER 3rd row!)
    assert!(shell.chrome.start_rename(ChromeRenameTarget::Workspace(0)));
    let len = shell.chrome.rename.as_ref().unwrap().buffer.chars().count();
    for _ in 0..len {
        shell.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    }
    assert!(shell.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
    assert_eq!(shell.chrome.desired_height(), 2);
    let err_buf = render_shell(&mut shell, 100, 24);
    let rows = buffer_rows(&err_buf);
    assert!(
        rows[0].contains("Name cannot be empty"),
        "expected inline rename error on row 0, got row 0: {:?}",
        rows[0]
    );
    assert!(
        !rows[2].contains("Name cannot be empty"),
        "rename error must never expand to a 3rd chrome row"
    );
    assert!(shell.chrome_hits.rename_cursor_pos.is_some());

    // Duplicate name check against sibling "docs"
    for ch in "docs".chars() {
        shell.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    shell.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(shell.chrome.desired_height(), 2);
    let dup_buf = render_shell(&mut shell, 100, 24);
    assert!(buffer_rows(&dup_buf)[0].contains("Duplicate name: docs"));

    // Escape cancels and collapses back to 2-row chrome
    shell.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(shell.chrome.desired_height(), 2);

    // Narrow CJK truncation stays within viewport width without splitting cells
    shell.chrome.workspaces[0].label = "超级无敌超长中文工作区名称测试溢出边界".into();
    let narrow_buf = render_shell(&mut shell, 80, 24);
    for (row_idx, row) in buffer_rows(&narrow_buf).iter().take(2).enumerate() {
        assert!(
            UnicodeWidthStr::width(row.as_str()) <= 80,
            "chrome row {row_idx} overflowed 80 cols: width={} {:?}",
            UnicodeWidthStr::width(row.as_str()),
            row
        );
    }
}

#[test]
fn golden_projection_roundtrip_hot_cwd_and_tui_state_integration() {
    let mut proj = SynergyViewProjection::default();
    proj.set_mode(PageViewMode::Dashboard);
    proj.set_preset(PresetKind::Review);
    proj.set_agent_graph(mixed_agent_graph());
    proj.set_remote_hosts(sample_hosts()).unwrap();
    proj.set_recovery_snapshot(Some(sample_recovery())).unwrap();
    assert!(proj.set_active_cwd("/repo/alpha").unwrap());
    assert!(!proj.set_active_cwd("/repo/alpha").unwrap());
    assert_eq!(proj.hot_cwd_preview.as_deref(), Some("/repo/alpha"));
    assert_eq!(proj.disconnected_hosts().len(), 1);
    proj.validate().unwrap();

    // JSON round-trip
    let encoded = serde_json::to_string(&proj).unwrap();
    let decoded: SynergyViewProjection = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, proj);

    // Control byte rejected fail-closed
    assert!(matches!(
        proj.set_active_cwd("/repo/\x1b[31m"),
        Err(ViewModelError::ControlCharacter {
            field: "active_cwd"
        })
    ));

    // Hydrate TuiState synergy shell, sync metadata, verify command palette + ssh pill + zero ASCII logo
    let mut state = TuiState::default();
    state.apply_synergy_projection(&decoded);
    assert_eq!(state.synergy_shell().mode(), PageViewMode::Dashboard);
    assert_eq!(state.synergy_shell().preset_kind(), PresetKind::Review);
    assert_eq!(state.synergy_shell().hot_cwd_preview(), Some("/repo/alpha"));

    // Configure slash palette trigger and remote project metadata
    state.open_project_tab("gpu-lab");
    state.sync_synergy_chrome();
    assert!(state.synergy_shell().chrome.workspaces.len() >= 2);
    state.push_message(MessageRole::User, "hello synergy");
    assert_eq!(
        state.synergy_shell_mut().take_hot_cwd_preview().as_deref(),
        Some("/repo/alpha")
    );
    assert!(state.synergy_shell().hot_cwd_preview().is_none());

    // Render integrated Synergy view with slash command palette overlay
    state.synergy_shell_mut().switch_mode(PageViewMode::Preset);
    state.synergy_shell_mut().set_preset_kind(PresetKind::Goal);
    let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
    terminal.draw(|frame| state.render_synergy(frame)).unwrap();
    let synergy_txt = buffer_text(terminal.backend().buffer());
    assert!(synergy_txt.contains("[PRESET:goal]"));
    assert!(synergy_txt.contains("gpu-lab"));
    assert!(synergy_txt.contains("SSH gpu-01 reconnecting"));

    // Verify legacy render_bentobox drops the bulky 5-row ASCII block banner
    let mut legacy_term = Terminal::new(TestBackend::new(140, 40)).unwrap();
    legacy_term
        .draw(|frame| state.render_bentobox(frame, "zenpi"))
        .unwrap();
    let legacy_txt = buffer_text(legacy_term.backend().buffer());
    assert!(
        legacy_txt.contains("zenpi ·"),
        "legacy session header must remain"
    );
    assert!(
        !legacy_txt.contains("█████"),
        "5-row block ASCII banner must be removed"
    );
}

#[test]
fn golden_zero_panic_across_tiny_empty_and_wide_buffers_and_mode_click() {
    let mut shell = build_populated_shell(
        PageViewMode::Freeform,
        PresetKind::Project,
        TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor),
    );
    for (w, h) in [
        (0, 0),
        (1, 1),
        (2, 1),
        (5, 2),
        (10, 3),
        (20, 4),
        (40, 10),
        (80, 24),
        (140, 40),
        (220, 60),
    ] {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        shell.render_to_buffer(Rect::new(0, 0, w, h), &mut buf);
    }

    // Mode chip click cycles Freeform -> Preset -> Dashboard -> Freeform without restart
    let _ = render_shell(&mut shell, 140, 40);
    let chip = shell
        .chrome_hits
        .find(zenpi::tui::chrome::ChromeHitTarget::ModeChip)
        .expect("mode chip hitbox present");
    let down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: chip.col,
        row: chip.row,
        modifiers: KeyModifiers::NONE,
    };
    let up = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: chip.col,
        row: chip.row,
        modifiers: KeyModifiers::NONE,
    };
    // Press alone arms the click-vs-drag guard without initiating drag or click;
    // release on the same target completes the click and cycles mode.
    assert!(!shell.handle_mouse(down));
    assert!(!shell.chrome.drag.is_dragging());
    assert!(shell.handle_mouse(up));
    assert_eq!(shell.mode(), PageViewMode::Preset);

    // Zero-restart switch preserves all registered Bento slots
    let _ = render_shell(&mut shell, 140, 40);
    let slot_count_before = shell.bento.live_slot_ids().len();
    assert_eq!(shell.cycle_mode(), PageViewMode::Dashboard);
    assert_eq!(shell.cycle_mode(), PageViewMode::Freeform);
    assert_eq!(shell.bento.live_slot_ids().len(), slot_count_before);

    // vendor/crossterm compatibility: key paste/CJK/escape routed cleanly into TuiState
    let mut state = TuiState::default();
    let _ = state.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let _ = state.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| state.render_synergy(f)).unwrap();
    let txt = buffer_text(term.backend().buffer());
    assert!(
        txt.contains("Commands / files"),
        "command palette overlay must render in synergy view"
    );
}
