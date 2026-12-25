use std::io::IsTerminal;

use ratatui::style::{Color, Style};
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use zenpi::render::{RenderStyleSheet, render_markdown_with_theme};
use zenpi::synergy::tokens::{ColorDepth, Rgb, ThemeMode};
use zenpi::tui::inline_term::{
    CSI_RESET_SCROLL_REGION, CSI_SYNC_END, CSI_SYNC_START, ESC_REVERSE_INDEX, InlineTerminal,
    OSC_133_COMMAND_START, OSC_133_OUTPUT_START, OSC_133_PROMPT_START, TestInlineBackend,
    wrap_line_preserving_urls,
};
use zenpi::tui::probe::HostTerminalPalette;
use zenpi::tui::stream_commit::{
    COMPACT_TOOL_PREVIEW_LINES, MarkdownStreamCollector, render_subagent_card, render_tool_card,
    render_trajectory_card, render_user_card,
};
use zenpi::tui::terminal::{
    INLINE_CLEANUP_SEQ, ScreenMode, TerminalGuard, validate_inline_tty, write_restore_sequences,
};
use zenpi::tui::theme::{Attention, TuiTheme};
use zenpi::tui::transcript::{ToolCard, ToolCardStatus};

fn line_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn is_legacy_ansi8(color: Color) -> bool {
    !matches!(
        color,
        Color::Reset | Color::Rgb(_, _, _) | Color::Indexed(_)
    )
}

fn assert_no_legacy_ansi(style: Style, ctx: &str) {
    assert!(
        style.fg.is_none_or(|c| !is_legacy_ansi8(c)),
        "legacy fg in {ctx}"
    );
    assert!(
        style.bg.is_none_or(|c| !is_legacy_ansi8(c)),
        "legacy bg in {ctx}"
    );
}

fn has_span_fg(lines: &[Line<'_>], needle: &str, fg: Option<Color>) -> bool {
    lines
        .iter()
        .flat_map(|l| &l.spans)
        .any(|s| s.content == needle && s.style.fg == fg)
}

fn has_prefix_fg(lines: &[Line<'_>], prefix: &str, fg: Option<Color>) -> bool {
    lines
        .iter()
        .flat_map(|l| &l.spans)
        .any(|s| s.content.starts_with(prefix) && s.style.fg == fg)
}

fn assert_no_forbidden_screen_or_mouse_escapes(raw: &str, ctx: &str) {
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
            "forbidden escape {seq:?} emitted in {ctx}"
        );
    }
}

fn assert_sheet_clean(s: RenderStyleSheet, label: &str) {
    for st in [
        s.text,
        s.muted,
        s.h1,
        s.h2,
        s.h3,
        s.bold,
        s.italic,
        s.strike,
        s.inline_code,
        s.code_block,
        s.code_border,
        s.quote_bar,
        s.quote_text,
        s.bullet,
        s.link,
        s.rule,
        s.diff_add,
        s.diff_del,
        s.diff_hunk,
        s.syntax_keyword,
        s.syntax_string,
        s.syntax_comment,
        s.syntax_number,
        s.table_border,
        s.table_header,
    ] {
        assert_no_legacy_ansi(st, label);
    }
}

#[test]
fn theme_render_stylesheet_has_zero_legacy_ansi_across_depths_and_modes() {
    let dark_tc = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
    let light_tc = TuiTheme::new(ThemeMode::Light, ColorDepth::TrueColor);
    let dark_256 = TuiTheme::new(ThemeMode::Dark, ColorDepth::Ansi256);
    let mono = TuiTheme::new(ThemeMode::Dark, ColorDepth::Mono);
    let host = HostTerminalPalette {
        fg: Some(Rgb::hex(0xe6e8ec)),
        bg: Some(Rgb::hex(0x16181d)),
        ansi: [None; 16],
    };
    let native = dark_tc.adapt_to_host(&host, true);

    for (label, theme) in [
        ("dark_tc", &dark_tc),
        ("light_tc", &light_tc),
        ("dark_256", &dark_256),
        ("mono", &mono),
        ("native", &native),
    ] {
        assert_sheet_clean(theme.render_style_sheet(true), label);
    }
    let sheet = dark_tc.render_style_sheet(true);
    assert_ne!(sheet.h1, sheet.h2);
    assert_ne!(sheet.h2, sheet.h3);
    assert!(sheet.inline_code.bg.is_some() && sheet.code_block.bg.is_some());
}

#[test]
fn themed_markdown_renders_unicode_typography_and_ascii_fallback() {
    let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
    let src = "# H1\n\n## H2\n\n### H3\n\n> quoted note\n\n- top item\n  - nested item\n\n---\n\nInline `code` and ~~old~~ and [docs](https://example.test)";

    let uni_sheet = theme.render_style_sheet(true);
    let uni_lines = render_markdown_with_theme(src, 80, uni_sheet);
    let uni_text: Vec<String> = uni_lines.iter().map(line_text).collect();
    assert!(uni_text.iter().any(|l| l.starts_with("▎ quoted note")));
    assert!(uni_text.iter().any(|l| l.starts_with("• top item")));
    assert!(uni_text.iter().any(|l| l.starts_with("  ◦ nested item")));
    assert!(uni_text.iter().any(|l| l.starts_with("────")));
    assert!(
        uni_lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.content == "code" && s.style.bg == uni_sheet.inline_code.bg)
    );
    for span in uni_lines.iter().flat_map(|l| &l.spans) {
        assert_no_legacy_ansi(span.style, "themed markdown span");
    }

    let ascii_text: Vec<String> =
        render_markdown_with_theme(src, 80, theme.render_style_sheet(false))
            .iter()
            .map(line_text)
            .collect();
    assert!(ascii_text.iter().any(|l| l.starts_with("| quoted note")));
    assert!(ascii_text.iter().any(|l| l.starts_with("- top item")));
    assert!(ascii_text.iter().any(|l| l.starts_with("  * nested item")));
    assert!(ascii_text.iter().any(|l| l.starts_with("----")));
}

#[test]
fn themed_markdown_colors_unified_diffs_and_lexical_syntax() {
    let sheet = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor).render_style_sheet(true);

    let diff_md = "```diff\n--- a/lib.rs\n+++ b/lib.rs\n@@ -1,2 +1,2 @@\n-let old = 1;\n+let new = 2;\n context\n```";
    let diff = render_markdown_with_theme(diff_md, 80, sheet);
    assert!(has_prefix_fg(&diff, "@@", sheet.diff_hunk.fg));
    assert!(has_prefix_fg(&diff, "+let new", sheet.diff_add.fg));
    assert!(has_prefix_fg(&diff, "-let old", sheet.diff_del.fg));
    assert!(has_prefix_fg(&diff, "+++ b/", sheet.muted.fg));

    let rust = render_markdown_with_theme(
        "```rust\nfn greet<'a>() -> &'a str {\n    let msg = \"hi\"; // note\n    let n = 42;\n    msg\n}\n```",
        80,
        sheet,
    );
    assert!(has_span_fg(&rust, "fn", sheet.syntax_keyword.fg));
    assert!(has_span_fg(&rust, "\"hi\"", sheet.syntax_string.fg));
    assert!(has_span_fg(&rust, "// note", sheet.syntax_comment.fg));
    assert!(has_span_fg(&rust, "42", sheet.syntax_number.fg));
    assert!(
        !rust
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.content.contains("'a") && s.style.fg == sheet.syntax_string.fg)
    );

    let py = render_markdown_with_theme(
        "```python\ndef run(): # cmt\n    return 123\n```",
        80,
        sheet,
    );
    assert!(has_span_fg(&py, "def", sheet.syntax_keyword.fg));
    assert!(has_span_fg(&py, "# cmt", sheet.syntax_comment.fg));
    assert!(has_span_fg(&py, "123", sheet.syntax_number.fg));

    let json = render_markdown_with_theme(
        "```json\n{\"name\": \"zenpi\", \"ok\": true, \"n\": 7}\n```",
        80,
        sheet,
    );
    assert!(has_span_fg(&json, "\"zenpi\"", sheet.syntax_string.fg));
    assert!(has_span_fg(&json, "true", sheet.syntax_keyword.fg));
    assert!(has_span_fg(&json, "7", sheet.syntax_number.fg));

    let toml = render_markdown_with_theme(
        "```toml\nenabled = true # cfg\nname = \"zenpi\"\n```",
        80,
        sheet,
    );
    assert!(has_span_fg(&toml, "true", sheet.syntax_keyword.fg));
    assert!(has_span_fg(&toml, "\"zenpi\"", sheet.syntax_string.fg));
    assert!(has_span_fg(&toml, "# cfg", sheet.syntax_comment.fg));
}

#[test]
fn themed_markdown_aligns_cjk_gfm_pipe_tables_and_respects_narrow_widths() {
    let sheet = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor).render_style_sheet(true);
    let table_md = "| 名称 | Status | Count |\n| --- | :---: | ---: |\n| 中文 | **ok** | 12 |\n| 日本語 | `run` | 345 |";

    let lines = render_markdown_with_theme(table_md, 80, sheet);
    assert_eq!(lines.len(), 4);
    let texts: Vec<String> = lines.iter().map(line_text).collect();
    assert!(texts[1].contains('─') && texts[1].contains('┼'));

    let cols_of = |row: &str, ch: char| -> Vec<usize> {
        row.match_indices(ch)
            .map(|(idx, _)| UnicodeWidthStr::width(&row[..idx]))
            .collect()
    };
    let expected = cols_of(&texts[0], '│');
    assert_eq!(expected.len(), 2);
    assert_eq!(cols_of(&texts[1], '┼'), expected);
    assert_eq!(cols_of(&texts[2], '│'), expected);
    assert_eq!(cols_of(&texts[3], '│'), expected);

    for width in [1, 4, 12, 20] {
        let narrow = render_markdown_with_theme(table_md, width, sheet);
        assert!(
            narrow
                .iter()
                .all(|l| UnicodeWidthStr::width(line_text(l).as_str()) <= width),
            "table overflowed width={width}"
        );
    }
}

#[test]
fn screen_mode_tty_guard_and_restore_sequences_are_fail_closed() {
    assert!(validate_inline_tty(true, true).is_ok());
    for pair in [(false, true), (true, false), (false, false)] {
        let err = validate_inline_tty(pair.0, pair.1).unwrap_err().to_string();
        assert!(err.contains("--mode headless"), "missing hint: {err}");
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        let err = TerminalGuard::enter_mode(ScreenMode::InlineMain)
            .err()
            .expect("non-TTY InlineMain must fail closed")
            .to_string();
        assert!(err.contains("--mode headless"));
    }

    let mut inline_buf = Vec::new();
    write_restore_sequences(&mut inline_buf, ScreenMode::InlineMain).unwrap();
    let inline_seq = String::from_utf8(inline_buf).unwrap();
    assert!(inline_seq.contains(std::str::from_utf8(INLINE_CLEANUP_SEQ).unwrap()));
    assert_no_forbidden_screen_or_mouse_escapes(&inline_seq, "InlineMain restore");

    let mut alt_buf = Vec::new();
    write_restore_sequences(&mut alt_buf, ScreenMode::AltScreen).unwrap();
    assert!(String::from_utf8(alt_buf).unwrap().contains("\x1b[?1049l"));
}

#[test]
fn inline_terminal_decstbm_sync_osc133_resize_and_zero_alt_or_mouse() {
    let mut term = InlineTerminal::new(TestInlineBackend::new(40, 10)).unwrap();
    term.emit_osc133_prompt_start().unwrap();
    term.emit_osc133_command_start().unwrap();
    term.emit_osc133_output_start().unwrap();

    term.set_cursor(Some((2, 1)));
    let area = term
        .draw_viewport(3, |r, buf| {
            buf.set_string(r.x, r.y, "──── live composer ────", Style::default());
            buf.set_string(r.x, r.y + 1, "› hello", Style::default());
            buf.set_string(r.x, r.y + 2, "~/repo · gpt-5", Style::default());
        })
        .unwrap();
    assert_eq!((area.height, term.viewport_top()), (3, 0));

    term.insert_history_lines(&[Line::from("turn 1"), Line::from("turn 2")])
        .unwrap();
    assert_eq!(term.viewport_top(), 2);
    let screen = term.backend().screen_lines();
    assert_eq!(
        (screen[0].as_str(), screen[1].as_str(), screen[3].as_str()),
        ("turn 1", "turn 2", "› hello")
    );

    let more: Vec<Line<'static>> = (3..=12).map(|i| Line::from(format!("turn {i}"))).collect();
    term.insert_history_lines(&more).unwrap();
    assert_eq!(term.viewport_top(), 7);
    assert!(term.backend().scrollback().iter().any(|l| l == "turn 1"));
    assert_eq!(term.backend().viewport_lines(7, 3)[1], "› hello");

    let raw = term.backend().raw_output();
    for required in [
        CSI_SYNC_START,
        CSI_SYNC_END,
        ESC_REVERSE_INDEX,
        "\x1b[1;7r",
        CSI_RESET_SCROLL_REGION,
        OSC_133_PROMPT_START,
        OSC_133_COMMAND_START,
        OSC_133_OUTPUT_START,
    ] {
        assert!(
            raw.contains(required),
            "missing expected sequence {required:?}"
        );
    }
    assert_no_forbidden_screen_or_mouse_escapes(&raw, "inline history & draw");

    term.backend_mut().clear_raw_output();
    term.backend_mut().resize(30, 8);
    term.handle_resize(30, 8).unwrap();
    assert_eq!(term.size(), (30, 8));
    term.draw_viewport(2, |r, buf| {
        buf.set_string(r.x, r.y, "› resized", Style::default());
        buf.set_string(r.x, r.y + 1, "footer", Style::default());
    })
    .unwrap();
    let resize_raw = term.backend().raw_output();
    assert!(resize_raw.contains(CSI_SYNC_START) && resize_raw.contains(CSI_SYNC_END));
    assert!(!resize_raw.contains("\x1b[3J"));
    assert_no_forbidden_screen_or_mouse_escapes(&resize_raw, "inline resize");
    assert_eq!(
        term.backend().viewport_lines(term.viewport_top(), 2)[0],
        "› resized"
    );
}

#[test]
fn wrap_line_preserving_urls_never_splits_long_links() {
    let url = "https://github.com/weiyangzen/zenpi/pull/9876543210/files";
    let line = Line::from(format!("Review {url} before merging 中文内容"));
    let texts: Vec<String> = wrap_line_preserving_urls(&line, 24)
        .iter()
        .map(line_text)
        .collect();
    assert!(texts.iter().any(|row| row == url), "URL split: {texts:?}");
    assert!(
        texts
            .iter()
            .filter(|r| r.as_str() != url)
            .all(|r| UnicodeWidthStr::width(r.as_str()) <= 24)
    );
}

#[test]
fn markdown_stream_collector_gates_code_fences_tables_and_flushes_cleanly() {
    let sheet = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor).render_style_sheet(true);
    let mut c = MarkdownStreamCollector::new();

    assert!(c.push_delta("Hello **world", 60, sheet).is_empty());
    assert!(!c.uncommitted_lines(60, sheet).is_empty());

    let out = c.push_delta("**\nNext", 60, sheet);
    assert_eq!(
        (out.len(), line_text(&out[0]).as_str(), c.pending_text()),
        (1, "Hello world", "Next")
    );

    let out = c.push_delta(" line\n```rust\nfn main() {\n", 60, sheet);
    assert_eq!((out.len(), line_text(&out[0]).as_str()), (1, "Next line"));
    assert!(c.in_open_fence());
    assert!(c.push_delta("    let x = 42;\n", 60, sheet).is_empty());
    assert!(!c.uncommitted_lines(60, sheet).is_empty());

    let code = c.push_delta("}\n```\n", 60, sheet);
    assert!(!c.in_open_fence() && c.is_empty());
    assert!(has_span_fg(&code, "fn", sheet.syntax_keyword.fg));

    assert!(
        c.push_delta("| A | B |\n| --- | --- |\n| 1 | 2 |\n", 60, sheet)
            .is_empty()
    );
    let table = c.finish(60, sheet);
    assert!(table.iter().map(line_text).any(|l| l.contains('┼')) && c.is_empty());
}

#[test]
fn compact_cards_render_cleanly_without_k0_slop_or_legacy_ansi() {
    let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
    let user = render_user_card("refactor render.rs", 60, &theme, true);
    assert_eq!(
        (
            user.len(),
            line_text(&user[0]).starts_with("› refactor render.rs")
        ),
        (1, true)
    );

    let card = ToolCard {
        call_id: "call_internal_999".into(),
        tool_name: "read".into(),
        target: "src/render.rs".into(),
        status: ToolCardStatus::Success,
        output: (1..=20)
            .map(|i| format!("output line {i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    };
    let collapsed = render_tool_card(&card, false, 60, &theme, true);
    assert_eq!(collapsed.len(), 1 + COMPACT_TOOL_PREVIEW_LINES + 1);
    assert!(line_text(&collapsed[0]).starts_with("✓ read src/render.rs"));
    assert!(line_text(collapsed.last().unwrap()).contains("+10 lines"));
    assert!(
        !collapsed
            .iter()
            .map(line_text)
            .any(|l| l.contains("call_internal_999"))
    );
    assert_eq!(render_tool_card(&card, true, 60, &theme, true).len(), 21);

    let sub = render_subagent_card(
        "worker-1",
        Attention::DoneUnseen,
        "finished · 3.1s",
        60,
        &theme,
        true,
    );
    assert_eq!(
        (sub.len(), line_text(&sub[0]).contains("worker-1")),
        (1, true)
    );

    let traj = render_trajectory_card(
        "Session Trajectory",
        "4 turns · $0.02",
        &["turn 1 · read", "turn 2 · edit"],
        60,
        &theme,
        true,
    );
    assert_eq!(
        (
            traj.len(),
            line_text(&traj[0]).starts_with("▎ Session Trajectory")
        ),
        (3, true)
    );

    for span in user
        .iter()
        .chain(&collapsed)
        .chain(&sub)
        .chain(&traj)
        .flat_map(|l| &l.spans)
    {
        assert_no_legacy_ansi(span.style, "compact card");
    }
}
