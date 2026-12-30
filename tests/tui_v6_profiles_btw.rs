//! ZPT-014 visual golden, 3-state hibernation, profile switcher & zero-Tokio `/btw` UX suite:
//! - L1 Tab AccentToken + compact profile pill (`codex·xhigh`) & L2 Page inherited vs
//!   overridden badge (`⚡flash`) + calm `◌` (`Hibernated`) / `●` (`BusyBackground`) glyphs
//!   with strict `K0 = 0%` anti-slop and ZERO floating top-right canvas occlusion (`V182` `Q3`)
//! - 3-state `PageResidency` transitions preserving live streams, approvals, and pinned `/btw`
//!   in `BusyBackground` while hibernating 50 quiescent pages to `<= 128 KiB` dirty RAM total
//!   and `< 2.0 ms` wake
//! - `/profile tab <name>`, `/profile page <name|inherit>` non-escalation + fuzzy palette switcher
//! - Zero-Tokio `/btw <question>` in `--mode tui` (instant Bento split over shared
//!   `Arc<LineageSnapshot>`, zero file copy) AND `--solo` (inline card, `Esc` cancel/dismiss,
//!   `/copy btw`, zero workbench imports)

mod support;

use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;
use support::scripted::{ScriptedBackend, text};
use tempfile::tempdir;
use unicode_width::UnicodeWidthStr;
use zenpi::approval::ApprovalRequest;
use zenpi::core::btw::BtwRunnerFn;
use zenpi::core::{Agent, Turn, TurnRole};
use zenpi::session::SessionStore;
use zenpi::synergy::btw_contract::BtwStatus;
use zenpi::synergy::profile::{ApprovalLevel, PageResidency, ProjectTabProfile};
use zenpi::synergy::tokens::{AccentToken, ColorDepth, ThemeMode};
use zenpi::tools::{ToolOrigin, ToolSideEffect};
use zenpi::tui::chrome::{
    ChromeBar, ChromeHitMap, ChromePageProfileBadge, ChromeTabProfileBadge,
    format_page_override_badge, format_tab_profile_pill, residency_glyph,
};
use zenpi::tui::inline_term::TestInlineBackend;
use zenpi::tui::palette::{PaletteItemKind, PaletteProfileEntry, PaletteState};
use zenpi::tui::slash::dispatch_v6_slash_input;
use zenpi::tui::solo::btw::SoloBtwCard;
use zenpi::tui::solo::view::SoloKeyAction;
use zenpi::tui::solo::{SoloConfig, SoloShellState, run_solo_with_backend};
use zenpi::tui::theme::TuiTheme;
use zenpi::tui::{TuiEffect, TuiState};

fn render_state(state: &mut TuiState, w: u16, h: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| state.render(f)).unwrap();
    term.backend().buffer().clone()
}

fn buf_rows(buf: &Buffer) -> Vec<String> {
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

fn sample_approval(id: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        turn_id: "turn-1".into(),
        call_id: "call-1".into(),
        tool: "write_file".into(),
        side_effect: ToolSideEffect::WorkspaceWrite,
        origin: ToolOrigin::AgentTool,
        arguments: json!({"path": "src/lib.rs"}),
        preview: None,
        policy_digest: None,
        lease_id: None,
    }
}

#[test]
fn l1_l2_chrome_renders_accent_profile_pills_and_residency_glyphs_with_zero_canvas_occlusion() {
    let mut state = TuiState::default();
    assert!(state.subtab_add_in_place(Some("fast".into())));
    assert!(state.subtab_add_in_place(Some("bg-busy".into())));
    assert!(state.subtab_select(0));

    // Set L1 Tab profile (`codex·xhigh`, Cobalt accent) & L2 Page 1 override (`⚡flash`).
    assert!(dispatch_v6_slash_input(
        &mut state,
        None,
        "/profile tab codex"
    ));
    assert!(state.subtab_select(1));
    assert!(dispatch_v6_slash_input(
        &mut state,
        None,
        "/profile page flash"
    ));

    // Mark page 0 as Hibernated (`◌`) and page 2 as BusyBackground (`●`) in chrome badges.
    assert!(state.subtab_select(1));
    state.shell.chrome.set_page_profile_badge(
        "subtab-0",
        ChromePageProfileBadge {
            override_pill: None,
            residency: PageResidency::Hibernated,
            has_pinned_btw: false,
        },
    );
    state.shell.chrome.set_page_profile_badge(
        "subtab-2",
        ChromePageProfileBadge {
            override_pill: None,
            residency: PageResidency::BusyBackground,
            has_pinned_btw: false,
        },
    );

    let buf = render_state(&mut state, 140, 28);
    let rows = buf_rows(&buf);

    // Row 0 (L1 Tab): contains compact profile pill `codex·xhigh` inline in L1 pill.
    assert!(
        rows[0].contains("codex·xhigh"),
        "expected L1 profile pill `codex·xhigh` in row 0, got: {}",
        rows[0]
    );
    // Row 1 (L2 Page strip): contains `⚡flash` override pill on page 1, calm `◌` on Hibernated
    // page 0, calm `●` on BusyBackground page 2, and NO noisy "inherited" label (`K0 = 0%`).
    assert!(
        rows[1].contains("⚡flash"),
        "expected L2 override badge `⚡flash` in row 1, got: {}",
        rows[1]
    );
    assert!(
        rows[1].contains('◌'),
        "expected calm Hibernated glyph `◌` in row 1, got: {}",
        rows[1]
    );
    assert!(
        rows[1].contains('●'),
        "expected calm BusyBackground glyph `●` in row 1, got: {}",
        rows[1]
    );
    assert!(
        !rows[1].to_ascii_lowercase().contains("inherited"),
        "K0=0% anti-slop violated: row 1 printed noisy 'inherited' text: {}",
        rows[1]
    );

    // Chrome height strictly <= 2 rows and ZERO floating top-right canvas occlusion (V182 Q3):
    assert_eq!(state.hits.chrome_area.height, 2);
    let top_right_canvas: String = (100..140).map(|x| buf[(x, 2)].symbol()).collect::<String>();
    assert!(
        !top_right_canvas.contains("codex") && !top_right_canvas.contains("flash"),
        "V182 Q3 violated: floating top-right canvas occlusion found: {top_right_canvas:?}"
    );

    // Verify exact AccentToken color applied on L1 tab indicator glyph.
    let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
    let mut chrome = state.shell.chrome.clone();
    chrome.set_workspace_profile_badge(
        chrome.workspaces[0].id.clone(),
        ChromeTabProfileBadge {
            accent: Some(AccentToken::Coral),
            profile_pill: format_tab_profile_pill(&state.active_effective_profile(), true),
        },
    );
    let mut b2 = Buffer::empty(Rect::new(0, 0, 120, 2));
    let mut hits = ChromeHitMap::default();
    use ratatui::widgets::StatefulWidget;
    ChromeBar::new(&chrome, &theme).render(Rect::new(0, 0, 120, 2), &mut b2, &mut hits);
    let expected_coral = theme.accent_token_color(AccentToken::Coral);
    let has_coral_dot = (0..20).any(|x| b2[(x, 0)].fg == expected_coral);
    assert!(
        has_coral_dot,
        "L1 tab indicator must use configured AccentToken::Coral"
    );

    // Verify residency glyphs & ASCII fallbacks.
    assert_eq!(residency_glyph(PageResidency::Hibernated, true), "◌");
    assert_eq!(residency_glyph(PageResidency::BusyBackground, true), "●");
    assert_eq!(residency_glyph(PageResidency::Hibernated, false), "o");
    assert_eq!(residency_glyph(PageResidency::BusyBackground, false), "*");
    assert_eq!(format_page_override_badge(None, None, true), None);
}

#[test]
fn three_state_residency_preserves_live_work_and_hibernates_50_pages_under_128kib_and_2ms_wake() {
    let mut state = TuiState::default();
    assert!(state.subtab_add_in_place(Some("page-stream".into())));
    assert!(state.subtab_add_in_place(Some("page-approval".into())));
    assert!(state.subtab_add_in_place(Some("page-btw".into())));
    assert!(state.subtab_add_in_place(Some("page-idle".into())));

    // 1. Streaming page switches away -> BusyBackground (NEVER drops active stream scratch!).
    assert!(state.subtab_select(1));
    state.begin_stream_for_job(42);
    state.set_busy(true);
    let stream_pid = state.subtabs()[1].name.clone();
    assert_eq!(stream_pid, "page-stream");
    let tr_stream = state.switch_page_with_residency(4).unwrap();
    assert_eq!(tr_stream.to, PageResidency::BusyBackground);
    assert!(!tr_stream.drop_render_caches);
    assert_eq!(
        state.page_residency("default", 1),
        PageResidency::BusyBackground
    );
    state.discard_stream();
    state.set_busy(false);

    // 2. Pending approval page switches away -> BusyBackground (NEVER drops pending approval!).
    assert!(state.subtab_select(2));
    state.present_approval(sample_approval("req-keep-alive"));
    let tr_app = state.switch_page_with_residency(4).unwrap();
    assert_eq!(tr_app.to, PageResidency::BusyBackground);
    assert_eq!(state.approval_count(), 1);
    state.clear_activity_approvals();

    // 3. Pinned /btw page switches away -> BusyBackground (NEVER drops pinned /btw!).
    assert!(state.subtab_select(3));
    assert!(dispatch_v6_slash_input(
        &mut state,
        None,
        "/btw check pinned state"
    ));
    assert!(state.active_btw_state().is_some_and(|b| b.pinned));
    let tr_btw = state.switch_page_with_residency(4).unwrap();
    assert_eq!(tr_btw.to, PageResidency::BusyBackground);
    assert_eq!(
        state.page_residency("default", 3),
        PageResidency::BusyBackground
    );

    // Background quiesce transitions BusyBackground -> Hibernated cleanly!
    let tr_q = state.notify_background_page_quiesced("default", 1).unwrap();
    assert_eq!(tr_q.from, PageResidency::BusyBackground);
    assert_eq!(tr_q.to, PageResidency::Hibernated);
    assert!(tr_q.drop_render_caches);

    // 4. 50-hibernated-page dirty RAM <= 128 KiB (<= 3 KiB/page) & < 2.0 ms wake!
    let mut mem_state = TuiState::default();
    let mut proj_names = Vec::new();
    for tab_idx in 0..10 {
        let name = format!("repo-{tab_idx:02}");
        if tab_idx > 0 {
            assert!(mem_state.open_project_tab(name.clone()));
        } else {
            assert!(mem_state.rename_project_tab("default", name.clone()));
        }
        proj_names.push(name);
        // 6 subtabs per tab: indices 0..5 will be hibernated (50 hibernated pages total!), index 5 stays active.
        for sub_idx in 1..6 {
            assert!(mem_state.subtab_add_in_place(Some(format!("p-{sub_idx}"))));
        }
    }

    for (tab_idx, proj) in proj_names.iter().enumerate() {
        assert!(mem_state.select_project_tab(tab_idx));
        for page_idx in 0..5 {
            assert!(mem_state.subtab_select(page_idx));
            let page_id = if page_idx == 0 {
                "main".to_owned()
            } else {
                format!("local-{page_idx}-p-{page_idx}")
            };
            {
                let buf = mem_state.page_buffers_mut(proj, &page_id);
                // Seed ~64 KiB of markdown + transcript render caches + 48 compact 32B spine entries.
                buf.rendered_markdown = (0..128)
                    .map(|i| format!("md-{i}-{}", "x".repeat(256)))
                    .collect();
                buf.transcript_lines = (0..128)
                    .map(|i| format!("tr-{i}-{}", "y".repeat(256)))
                    .collect();
                buf.spine_entry_count = 48; // 48 * 32B = 1,536 B (<= 3 KiB/page!)
                assert!(buf.estimated_dirty_bytes() > 60 * 1024);
            }
            let tr = mem_state.switch_page_with_residency(5).unwrap();
            assert_eq!(tr.to, PageResidency::Hibernated);
            assert!(tr.drop_render_caches);
            let after_dirty = mem_state
                .page_buffers_mut(proj, &page_id)
                .estimated_dirty_bytes();
            assert!(
                after_dirty <= 3 * 1024,
                "hibernated page dirty bytes {after_dirty} > 3 KiB"
            );
        }
    }

    let total_dirty = mem_state.total_hibernated_dirty_bytes();
    assert!(
        total_dirty > 0 && total_dirty <= 128 * 1024,
        "50 hibernated pages dirty RAM = {total_dirty} bytes (limit <= 131072 bytes / 128 KiB)"
    );

    // Measure wake latency (`Hibernated -> Active`) across hibernated pages: MUST be < 2.0 ms!
    assert!(mem_state.select_project_tab(0));
    let t_wake = Instant::now();
    let wake_tr = mem_state.switch_page_with_residency(0).unwrap();
    let wake_us = t_wake.elapsed().as_micros();
    assert_eq!(wake_tr.to, PageResidency::Hibernated); // departing page 5 hibernated
    assert_eq!(
        mem_state.page_residency(&proj_names[0], 0),
        PageResidency::Active
    );
    assert!(
        wake_us < 2_000,
        "hibernated page wake took {wake_us}us (limit < 2000us / 2.0 ms)"
    );
}

#[test]
fn slash_profile_tab_page_and_fuzzy_palette_enforce_non_escalation() {
    let mut state = TuiState::default();
    assert!(state.subtab_add_in_place(Some("audit".into())));

    // Register custom named profiles and verify fuzzy palette switcher entries.
    state
        .register_named_profile(
            "codex",
            ProjectTabProfile {
                provider_profile: Some("codex".into()),
                reasoning_effort: Some("xhigh".into()),
                approval_mode: Some(ApprovalLevel::ReadOnly),
                accent: Some(AccentToken::Cobalt),
                ..ProjectTabProfile::default()
            },
        )
        .unwrap();
    state
        .register_named_profile(
            "flash",
            ProjectTabProfile {
                provider_profile: Some("flash".into()),
                model: Some("gemini-2.5-flash".into()),
                approval_mode: Some(ApprovalLevel::ReadOnly),
                accent: Some(AccentToken::Amber),
                ..ProjectTabProfile::default()
            },
        )
        .unwrap();

    // L1 Tab locked to ReadOnly.
    assert!(dispatch_v6_slash_input(
        &mut state,
        None,
        "/profile tab codex"
    ));
    assert_eq!(
        state.active_effective_profile().approval_mode,
        ApprovalLevel::ReadOnly
    );

    // L2 Page attempts to escalate to FullAccess WITHOUT --confirm -> strictly clamped to ReadOnly!
    assert!(dispatch_v6_slash_input(
        &mut state,
        None,
        "/profile page full"
    ));
    assert_eq!(
        state.active_effective_profile().approval_mode,
        ApprovalLevel::ReadOnly,
        "L2 /profile page full without --confirm must NEVER escalate approval_mode"
    );

    // L1 Tab attempts to escalate to FullAccess WITHOUT --confirm -> strictly clamped to ReadOnly!
    assert!(dispatch_v6_slash_input(
        &mut state,
        None,
        "/profile tab full"
    ));
    assert_eq!(
        state.active_effective_profile().approval_mode,
        ApprovalLevel::ReadOnly,
        "L1 /profile tab full without --confirm must NEVER escalate approval_mode"
    );

    // Explicit --confirm allows controlled widening at L2 Page AND L1 Tab.
    assert!(dispatch_v6_slash_input(
        &mut state,
        None,
        "/profile page full --confirm"
    ));
    assert_eq!(
        state.active_effective_profile().approval_mode,
        ApprovalLevel::FullAccess
    );
    assert!(dispatch_v6_slash_input(
        &mut state,
        None,
        "/profile page inherit"
    ));
    assert_eq!(
        state.active_effective_profile().approval_mode,
        ApprovalLevel::ReadOnly
    );

    assert!(dispatch_v6_slash_input(
        &mut state,
        None,
        "/profile tab workspace --confirm"
    ));
    assert_eq!(
        state.active_effective_profile().approval_mode,
        ApprovalLevel::WorkspaceWrite
    );

    // Override page to flash, then restore via `/profile page inherit`.
    assert!(dispatch_v6_slash_input(
        &mut state,
        None,
        "/profile page flash"
    ));
    assert_eq!(
        state.active_effective_profile().provider_profile.as_deref(),
        Some("flash")
    );
    assert!(dispatch_v6_slash_input(
        &mut state,
        None,
        "/profile page inherit"
    ));
    assert_eq!(
        state.active_effective_profile().provider_profile.as_deref(),
        Some("workspace")
    );

    // Fuzzy palette switcher returns /profile tab, /profile page, /btw, /copy btw + named profiles!
    let mut pal = PaletteState::new();
    pal.set_profiles(vec![
        PaletteProfileEntry {
            name: "codex".into(),
            detail: "gpt-5.4 xhigh".into(),
        },
        PaletteProfileEntry {
            name: "flash".into(),
            detail: "gemini-2.5-flash".into(),
        },
    ]);
    pal.open_slash("profile");
    assert!(
        pal.items()
            .iter()
            .any(|i| i.label == "/profile tab codex" && i.kind == PaletteItemKind::Profile)
    );
    assert!(
        pal.items()
            .iter()
            .any(|i| i.label == "/profile page flash" && i.kind == PaletteItemKind::Profile)
    );
    assert!(
        pal.items()
            .iter()
            .any(|i| i.label == "/profile page inherit")
    );

    pal.open_slash("btw");
    assert!(pal.items().iter().any(|i| i.label == "/btw"));
    assert!(pal.items().iter().any(|i| i.label == "/copy btw"));
}

#[test]
fn tui_mode_btw_opens_bento_split_sharing_parent_arc_lineage_snapshot_zero_copy() {
    let dir = tempdir().unwrap();
    let slab_dir = dir.path().join("tui-main-slab");
    let mut session = SessionStore::create_slab(&slab_dir, dir.path()).unwrap();
    session
        .append_turn(Turn::new("t1", TurnRole::User, "K".repeat(32 * 1024)))
        .unwrap();
    let (snapshot, spine) = session.lineage_snapshot().unwrap();
    let expected_addr = snapshot.extents[0].segment().as_ptr_addr();

    let mut state = TuiState::default();
    let runner: BtwRunnerFn = Arc::new(move |req, snap, sp, _agent, _cancelled, _emit| {
        assert_eq!(
            snap.extents[0].segment().as_ptr_addr(),
            expected_addr,
            "/btw Bento split must share parent Arc<LineageSnapshot> with zero file copy"
        );
        let tv = snap
            .frame_view(&sp[sp.len() - 1])
            .map_err(|e| e.to_string())?;
        assert_eq!(tv.content_utf8().len(), 32 * 1024);
        Ok(format!("side-answer: {}", req.question))
    });

    let handle = state
        .launch_tui_btw(
            "What prefix length is mapped?",
            session.session_id(),
            Arc::clone(&snapshot),
            Arc::clone(&spine),
            runner,
        )
        .unwrap();
    assert!(
        state
            .shell
            .bento
            .freeform
            .slots()
            .iter()
            .any(|s| s == "btw"),
        "/btw must open instant Bento side-pane split"
    );
    assert!(
        state
            .shell
            .bento
            .freeform
            .slots()
            .iter()
            .any(|s| s == "chat")
    );

    let receipt = handle.join();
    assert_eq!(receipt.status, BtwStatus::Completed);
    state.apply_btw_receipt(&receipt);
    assert_eq!(
        state.copy_last_btw().as_deref(),
        Some("side-answer: What prefix length is mapped?")
    );

    // `/copy btw` queues `TuiEffect::CopyText`.
    let _ = state.drain_effects();
    assert!(dispatch_v6_slash_input(&mut state, None, "/copy btw"));
    assert!(state.drain_effects().into_iter().any(|eff| matches!(
        eff,
        TuiEffect::CopyText(ref s) if s == "side-answer: What prefix length is mapped?"
    )));

    // `/btw cancel` closes the side-pane cleanly.
    assert!(dispatch_v6_slash_input(&mut state, None, "/btw cancel"));
    assert!(
        !state
            .shell
            .bento
            .freeform
            .slots()
            .iter()
            .any(|s| s == "btw")
    );
}

#[test]
fn solo_mode_inline_btw_card_esc_cancel_dismiss_copy_btw_and_zero_workbench_isolation() {
    // 1. Unit interaction: in-flight SoloBtwCard Esc cancels; completed card Esc dismisses.
    let mut st = SoloShellState::new("~/zenpi", "gpt-5.4", true);
    let mut card = SoloBtwCard::new("btw-1", "Why did test fail?", 1);
    st.btw_card = Some(card.clone());
    assert_eq!(
        st.handle_key(press(KeyCode::Esc, KeyModifiers::NONE)),
        SoloKeyAction::CancelBtw
    );
    card.status = BtwStatus::Completed;
    card.answer = "Because of missing accent token".into();
    st.btw_card = Some(card);
    let h = st.desired_viewport_height(80, 24);
    let area = Rect::new(0, 0, 80, h);
    let mut buf = Buffer::empty(area);
    st.render_viewport(area, &mut buf);
    let rendered = buf_rows(&buf).join("\n");
    assert!(rendered.contains("btw · done"), "{rendered}");
    assert!(rendered.contains("Why did test fail?"), "{rendered}");
    assert!(
        rendered.contains("Because of missing accent token"),
        "{rendered}"
    );

    // Esc on completed card dismisses cleanly.
    assert_eq!(
        st.handle_key(press(KeyCode::Esc, KeyModifiers::NONE)),
        SoloKeyAction::DismissBtw
    );
    assert!(st.btw_card.is_none());

    // 2. End-to-end `run_solo_with_backend`: `/btw <question>` -> `/copy btw` -> `Esc` dismiss!
    let dir = tempdir().unwrap();
    let slab_dir = dir.path().join("solo-slab");
    let mut session = SessionStore::create_slab(&slab_dir, dir.path()).unwrap();
    session
        .append_turn(Turn::new("s1", TurnRole::User, "Hello solo slab prefix"))
        .unwrap();
    let agent = Agent::new(session, Box::new(ScriptedBackend::new(vec![text("ok")])));
    let (tx, rx) = mpsc::channel();
    let driver = std::thread::spawn(move || {
        type_line(&tx, "/btw explain prefix");
        std::thread::sleep(Duration::from_millis(250));
        type_line(&tx, "/copy btw");
        std::thread::sleep(Duration::from_millis(120));
        tx.send(Event::Key(press(KeyCode::Esc, KeyModifiers::NONE)))
            .unwrap();
        std::thread::sleep(Duration::from_millis(80));
        tx.send(Event::Key(press(KeyCode::Char('d'), KeyModifiers::CONTROL)))
            .unwrap();
    });
    let cfg = SoloConfig {
        unicode: true,
        cwd: dir.path().to_path_buf(),
    };
    let (final_st, term) =
        run_solo_with_backend(agent, cfg, TestInlineBackend::new(90, 24), rx).unwrap();
    driver.join().unwrap();

    let copied = final_st
        .last_copied_btw
        .as_deref()
        .expect("/copy btw must record copied answer");
    assert!(
        copied.contains("explain prefix") && copied.contains("Hello solo slab prefix"),
        "unexpected /btw copied answer: {copied}"
    );
    assert!(
        final_st.btw_card.is_none(),
        "Esc must dismiss completed inline /btw card"
    );
    let raw = term.backend().raw_output();
    assert!(
        raw.contains("\x1b]52;c;"),
        "/copy btw must emit OSC-52 clipboard sequence"
    );
    for forbidden_esc in ["\x1b[?1049h", "\x1b[?1000h", "\x1b[?1006h"] {
        assert!(!raw.contains(forbidden_esc));
    }

    // 3. Static zero-workbench & zero-unsafe isolation audit over EVERY `src/tui/solo/*.rs`.
    let solo_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/tui/solo");
    for entry in std::fs::read_dir(&solo_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let txt = std::fs::read_to_string(&path).unwrap();
        assert!(
            txt.contains("#![forbid(unsafe_code)]"),
            "{} missing #![forbid(unsafe_code)]",
            path.display()
        );
        for bad in [
            "crate::tui::shell",
            "crate::tui::bento",
            "crate::tui::chrome",
            "crate::tui::workspace",
            "crate::tui::app_workspace",
            "crate::project_workspace",
            "crate::worktree",
            "crate::ssh",
        ] {
            assert!(
                !txt.contains(bad),
                "forbidden workbench/ssh import `{bad}` in {}",
                path.display()
            );
        }
    }
}
