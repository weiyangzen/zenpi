//! Clean-room main-screen inline terminal (`ZPT-011`).
//!
//! Renders a dynamic bottom live viewport inside synchronized output (`CSI ?2026h/l`)
//! while committing finished lines once into native terminal scrollback via
//! `DECSTBM` (`\x1b[t;br`) + Reverse Index (`\x1bM`). Zero alternate-screen or
//! mouse-capture escapes are ever emitted.

#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::io::{self, Write};

use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const CSI_SYNC_START: &str = "\x1b[?2026h";
pub const CSI_SYNC_END: &str = "\x1b[?2026l";
pub const CSI_RESET_SCROLL_REGION: &str = "\x1b[r";
pub const ESC_REVERSE_INDEX: &str = "\x1bM";
pub const CSI_HIDE_CURSOR: &str = "\x1b[?25l";
pub const CSI_SHOW_CURSOR: &str = "\x1b[?25h";
pub const CSI_CLEAR_LINE: &str = "\x1b[2K";
pub const CSI_CLEAR_TO_EOS: &str = "\x1b[J";
pub const LINE_RESET_SUFFIX: &str = "\x1b[0m\x1b]8;;\x07";
pub const OSC_133_PROMPT_START: &str = "\x1b]133;A\x07";
pub const OSC_133_COMMAND_START: &str = "\x1b]133;B\x07";
pub const OSC_133_OUTPUT_START: &str = "\x1b]133;C\x07";
pub const OSC_133_COMMAND_DONE: &str = "\x1b]133;D\x07";

/// Minimal byte-stream backend contract for [`InlineTerminal`].
pub trait InlineBackend {
    fn size(&self) -> io::Result<(u16, u16)>;
    fn cursor_position(&mut self) -> io::Result<(u16, u16)>;
    fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
}

/// Production [`InlineBackend`] backed by Crossterm queries and any [`Write`].
pub struct CrosstermInlineBackend<W: Write = io::Stdout> {
    writer: W,
}

impl CrosstermInlineBackend<io::Stdout> {
    pub fn stdout() -> Self {
        Self {
            writer: io::stdout(),
        }
    }
}

impl<W: Write> CrosstermInlineBackend<W> {
    pub fn new(writer: W) -> Self {
        Self { writer }
    }
}

impl<W: Write> InlineBackend for CrosstermInlineBackend<W> {
    fn size(&self) -> io::Result<(u16, u16)> {
        crossterm::terminal::size()
    }
    fn cursor_position(&mut self) -> io::Result<(u16, u16)> {
        match crossterm::cursor::position() {
            Ok(pos) => Ok(pos),
            Err(_) => Ok((0, self.size()?.1.saturating_sub(1))),
        }
    }
    fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer.write_all(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

/// Soft-wrap a [`Line`] to `width` cells without ever splitting `http://`,
/// `https://`, or `file://` URLs across line breaks.
pub fn wrap_line_preserving_urls(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    if width == 0 || line.width() <= width {
        return vec![line.clone()];
    }
    let (mut rows, mut cur_spans, mut cur_w) = (Vec::new(), Vec::new(), 0usize);
    let flush = |rows: &mut Vec<Line<'static>>, spans: &mut Vec<Span<'static>>, w: &mut usize| {
        trim_trailing_space_span(spans);
        rows.push(Line::from(std::mem::take(spans)));
        *w = 0;
    };
    for span in &line.spans {
        let style = span.style;
        for (tok, is_space) in tokenize_preserve_spaces(span.content.as_ref()) {
            let tw = UnicodeWidthStr::width(tok);
            let is_url = !is_space
                && (tok.starts_with("https://")
                    || tok.starts_with("http://")
                    || tok.starts_with("file://"));
            if is_url {
                if cur_w > 0 && cur_w.saturating_add(tw) > width {
                    flush(&mut rows, &mut cur_spans, &mut cur_w);
                }
                push_merged_span(&mut cur_spans, tok, style);
                cur_w = cur_w.saturating_add(tw);
            } else if is_space {
                if cur_w == 0 {
                    continue;
                }
                if cur_w.saturating_add(tw) <= width {
                    push_merged_span(&mut cur_spans, tok, style);
                    cur_w = cur_w.saturating_add(tw);
                } else {
                    flush(&mut rows, &mut cur_spans, &mut cur_w);
                }
            } else if cur_w.saturating_add(tw) <= width {
                push_merged_span(&mut cur_spans, tok, style);
                cur_w = cur_w.saturating_add(tw);
            } else if tw <= width {
                flush(&mut rows, &mut cur_spans, &mut cur_w);
                push_merged_span(&mut cur_spans, tok, style);
                cur_w = tw;
            } else {
                if cur_w > 0 {
                    flush(&mut rows, &mut cur_spans, &mut cur_w);
                }
                for g in tok.graphemes(true) {
                    let gw = UnicodeWidthStr::width(g);
                    if cur_w > 0 && cur_w.saturating_add(gw) > width {
                        flush(&mut rows, &mut cur_spans, &mut cur_w);
                    }
                    push_merged_span(&mut cur_spans, g, style);
                    cur_w = cur_w.saturating_add(gw);
                }
            }
        }
    }
    if !cur_spans.is_empty() || rows.is_empty() {
        rows.push(Line::from(cur_spans));
    }
    rows
}

fn tokenize_preserve_spaces(text: &str) -> Vec<(&str, bool)> {
    let mut out = Vec::new();
    let mut iter = text.char_indices().peekable();
    while let Some((start, ch)) = iter.next() {
        let ws = ch.is_whitespace();
        let mut end = start + ch.len_utf8();
        while let Some(&(next_idx, next_ch)) = iter.peek() {
            if next_ch.is_whitespace() != ws {
                break;
            }
            end = next_idx + next_ch.len_utf8();
            iter.next();
        }
        out.push((&text[start..end], ws));
    }
    out
}

fn push_merged_span(spans: &mut Vec<Span<'static>>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.style == style
    {
        last.content.to_mut().push_str(text);
    } else {
        spans.push(Span::styled(text.to_owned(), style));
    }
}

fn trim_trailing_space_span(spans: &mut Vec<Span<'static>>) {
    while let Some(last) = spans.last_mut() {
        let trimmed = last.content.trim_end_matches(' ');
        if trimmed.len() == last.content.len() {
            break;
        }
        if trimmed.is_empty() {
            spans.pop();
        } else {
            last.content = trimmed.to_owned().into();
            break;
        }
    }
}

/// Pure main-screen inline terminal separating scrollback commits from the
/// bottom live viewport.
pub struct InlineTerminal<B: InlineBackend> {
    backend: B,
    cols: u16,
    rows: u16,
    viewport_top: u16,
    viewport_height: u16,
    previous_buffer: Option<Buffer>,
    cursor: Option<(u16, u16)>,
}

impl<B: InlineBackend> InlineTerminal<B> {
    pub fn new(mut backend: B) -> io::Result<Self> {
        let (cols, rows) = backend.size()?;
        let (_, cy) = backend.cursor_position().unwrap_or((0, 0));
        Ok(Self {
            backend,
            cols,
            rows,
            viewport_top: cy.min(rows.saturating_sub(1)),
            viewport_height: 0,
            previous_buffer: None,
            cursor: None,
        })
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }
    pub const fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }
    pub const fn viewport_top(&self) -> u16 {
        self.viewport_top
    }
    pub const fn viewport_height(&self) -> u16 {
        self.viewport_height
    }
    pub fn set_cursor(&mut self, pos: Option<(u16, u16)>) {
        self.cursor = pos;
    }

    fn emit_raw(&mut self, s: &str) -> io::Result<()> {
        self.backend.write_raw(s.as_bytes())?;
        self.backend.flush()
    }

    pub fn emit_osc133_prompt_start(&mut self) -> io::Result<()> {
        self.emit_raw(OSC_133_PROMPT_START)
    }
    pub fn emit_osc133_command_start(&mut self) -> io::Result<()> {
        self.emit_raw(OSC_133_COMMAND_START)
    }
    pub fn emit_osc133_output_start(&mut self) -> io::Result<()> {
        self.emit_raw(OSC_133_OUTPUT_START)
    }
    pub fn emit_osc133_command_done(&mut self) -> io::Result<()> {
        self.emit_raw(OSC_133_COMMAND_DONE)
    }

    /// Commit completed lines above the bottom live viewport into native scrollback
    /// via `DECSTBM` (`\x1b[t;br`) + Reverse Index (`\x1bM`).
    pub fn insert_history_lines(&mut self, lines: &[Line<'static>]) -> io::Result<()> {
        if lines.is_empty() || self.cols == 0 || self.rows == 0 {
            return Ok(());
        }
        let width = usize::from(self.cols);
        let wrapped: Vec<Line<'static>> = lines
            .iter()
            .flat_map(|l| wrap_line_preserving_urls(l, width))
            .collect();
        if wrapped.is_empty() {
            return Ok(());
        }

        let mut out = String::with_capacity(wrapped.len() * 64 + 64);
        out.push_str(CSI_SYNC_START);
        out.push_str(CSI_HIDE_CURSOR);

        let free_below = self
            .rows
            .saturating_sub(self.viewport_top.saturating_add(self.viewport_height));
        let (mut push_count, mut push_rows) = (0usize, 0u16);
        for line in &wrapped {
            let need = physical_rows(line, width);
            if push_rows.saturating_add(need) <= free_below {
                push_rows = push_rows.saturating_add(need);
                push_count += 1;
            } else {
                break;
            }
        }

        if push_rows > 0 {
            let top_1 = self.viewport_top.saturating_add(1);
            let _ = write!(out, "\x1b[{top_1};{}r\x1b[{top_1};1H", self.rows);
            for _ in 0..push_rows {
                out.push_str(ESC_REVERSE_INDEX);
            }
            out.push_str(CSI_RESET_SCROLL_REGION);
            let mut row_1 = top_1;
            for line in &wrapped[..push_count] {
                let _ = write!(out, "\x1b[{row_1};1H");
                write_styled_line(&mut out, line);
                out.push_str(LINE_RESET_SUFFIX);
                row_1 = row_1.saturating_add(physical_rows(line, width));
            }
            self.viewport_top = self.viewport_top.saturating_add(push_rows);
        }

        let rest = &wrapped[push_count..];
        if !rest.is_empty() {
            if self.viewport_top > 0 {
                let top = self.viewport_top;
                let _ = write!(out, "\x1b[1;{top}r");
                for line in rest {
                    let _ = writeln!(out, "\x1b[{top};1H");
                    write_styled_line(&mut out, line);
                    out.push_str(LINE_RESET_SUFFIX);
                }
                out.push_str(CSI_RESET_SCROLL_REGION);
            } else {
                let _ = write!(out, "{CSI_RESET_SCROLL_REGION}\x1b[1;1H{CSI_CLEAR_TO_EOS}");
                for line in rest {
                    write_styled_line(&mut out, line);
                    out.push_str(LINE_RESET_SUFFIX);
                    out.push_str("\r\n");
                }
                self.previous_buffer = None;
            }
        }

        self.emit_cursor_restore(&mut out);
        out.push_str(CSI_SYNC_END);
        self.emit_raw(&out)
    }

    /// Render the dynamic bottom live viewport wrapped in `CSI ?2026h` / `?2026l`.
    pub fn draw_viewport<F>(&mut self, desired_height: u16, render: F) -> io::Result<Rect>
    where
        F: FnOnce(Rect, &mut Buffer),
    {
        let (cols, rows) = self.backend.size()?;
        if cols != self.cols || rows != self.rows {
            (self.cols, self.rows) = (cols, rows);
            self.viewport_top = self.viewport_top.min(rows.saturating_sub(1));
            self.previous_buffer = None;
        }
        let height = desired_height.min(self.rows);
        if self.cols == 0 || height == 0 {
            if self.viewport_height > 0 {
                self.clear_viewport()?;
            }
            return Ok(Rect::ZERO);
        }

        let area = Rect::new(0, 0, self.cols, height);
        let mut next = Buffer::empty(area);
        render(area, &mut next);

        let mut out = String::with_capacity(usize::from(self.cols) * usize::from(height) + 64);
        out.push_str(CSI_SYNC_START);
        out.push_str(CSI_HIDE_CURSOR);

        if self.viewport_top.saturating_add(height) > self.rows {
            let scroll = self
                .viewport_top
                .saturating_add(height)
                .saturating_sub(self.rows);
            let _ = write!(out, "{CSI_RESET_SCROLL_REGION}\x1b[{};1H", self.rows);
            for _ in 0..scroll {
                out.push('\n');
            }
            self.viewport_top = self.rows.saturating_sub(height);
            self.previous_buffer = None;
        }
        for y in height..self.viewport_height {
            let row_1 = self.viewport_top.saturating_add(y).saturating_add(1);
            let _ = write!(out, "\x1b[{row_1};1H{CSI_CLEAR_LINE}");
        }

        let prev_matches = self
            .previous_buffer
            .as_ref()
            .is_some_and(|p| p.area == next.area);
        for y in 0..height {
            let row_1 = self.viewport_top.saturating_add(y).saturating_add(1);
            let (mut active_style, mut cursor_col, mut x) = (None, None, 0u16);
            while x < self.cols {
                let cell = &next[(x, y)];
                if cell.diff_option == CellDiffOption::Skip {
                    x += 1;
                    continue;
                }
                let sym = cell.symbol();
                let cw = UnicodeWidthStr::width(sym).max(1) as u16;
                let changed = !prev_matches
                    || self
                        .previous_buffer
                        .as_ref()
                        .is_none_or(|p| &p[(x, y)] != cell);
                if !changed {
                    x = x.saturating_add(cw);
                    continue;
                }
                if cursor_col != Some(x) {
                    let _ = write!(out, "\x1b[{row_1};{}H", x.saturating_add(1));
                }
                let style = cell.style();
                if active_style != Some(style) {
                    push_full_sgr(&mut out, style);
                    active_style = Some(style);
                }
                out.push_str(if sym.is_empty() { " " } else { sym });
                x = x.saturating_add(cw);
                cursor_col = Some(x);
            }
            if active_style.is_some() {
                out.push_str(LINE_RESET_SUFFIX);
            }
        }

        self.viewport_height = height;
        self.emit_cursor_restore(&mut out);
        out.push_str(CSI_SYNC_END);
        self.emit_raw(&out)?;
        self.previous_buffer = Some(next);
        Ok(Rect::new(0, self.viewport_top, self.cols, height))
    }

    pub fn handle_resize(&mut self, cols: u16, rows: u16) -> io::Result<()> {
        (self.cols, self.rows) = (cols, rows);
        self.viewport_top = self.viewport_top.min(rows.saturating_sub(1));
        self.clear_from_viewport(false)
    }

    pub fn clear_viewport(&mut self) -> io::Result<()> {
        self.clear_from_viewport(true)
    }

    fn clear_from_viewport(&mut self, show_cursor: bool) -> io::Result<()> {
        self.viewport_height = 0;
        self.previous_buffer = None;
        if self.cols == 0 || self.rows == 0 {
            return Ok(());
        }
        let cursor = if show_cursor { CSI_SHOW_CURSOR } else { "" };
        let seq = format!(
            "{CSI_SYNC_START}{CSI_RESET_SCROLL_REGION}\x1b[{};1H{CSI_CLEAR_TO_EOS}{cursor}{CSI_SYNC_END}",
            self.viewport_top.saturating_add(1)
        );
        self.emit_raw(&seq)
    }

    fn emit_cursor_restore(&self, out: &mut String) {
        if let Some((cx, cy)) = self.cursor
            && self.viewport_height > 0
            && self.cols > 0
        {
            let col_1 = cx.min(self.cols.saturating_sub(1)).saturating_add(1);
            let row_1 = self
                .viewport_top
                .saturating_add(cy.min(self.viewport_height.saturating_sub(1)))
                .saturating_add(1);
            let _ = write!(out, "\x1b[{row_1};{col_1}H{CSI_SHOW_CURSOR}");
        }
    }
}

fn physical_rows(line: &Line<'_>, cols: usize) -> u16 {
    line.width()
        .div_ceil(cols.max(1))
        .clamp(1, usize::from(u16::MAX)) as u16
}

fn write_styled_line(out: &mut String, line: &Line<'_>) {
    for span in &line.spans {
        if !span.content.is_empty() {
            push_full_sgr(out, span.style);
            out.push_str(span.content.as_ref());
        }
    }
}

fn push_full_sgr(out: &mut String, style: Style) {
    out.push_str("\x1b[0");
    for (flag, code) in [
        (Modifier::BOLD, ";1"),
        (Modifier::DIM, ";2"),
        (Modifier::ITALIC, ";3"),
        (Modifier::UNDERLINED, ";4"),
        (Modifier::REVERSED, ";7"),
        (Modifier::CROSSED_OUT, ";9"),
    ] {
        if style.add_modifier.contains(flag) {
            out.push_str(code);
        }
    }
    for (opt, prefix, reset) in [(style.fg, 38u8, 39u8), (style.bg, 48u8, 49u8)] {
        if let Some(color) = opt {
            match color {
                Color::Rgb(r, g, b) => {
                    let _ = write!(out, ";{prefix};2;{r};{g};{b}");
                }
                Color::Indexed(idx) => {
                    let _ = write!(out, ";{prefix};5;{idx}");
                }
                _ => {
                    let _ = write!(out, ";{reset}");
                }
            }
        }
    }
    out.push('m');
}

/// Deterministic in-memory [`InlineBackend`] capturing raw ANSI escapes plus a
/// main-screen & scrollback VT grid for testing.
#[derive(Debug, Clone)]
pub struct TestInlineBackend {
    cols: u16,
    rows: u16,
    cursor_col: u16,
    cursor_row: u16,
    scroll_top: u16,
    scroll_bottom: u16,
    screen: Vec<Vec<char>>,
    scrollback: Vec<String>,
    raw_stream: Vec<u8>,
}

impl TestInlineBackend {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self::with_cursor(cols, rows, 0, 0)
    }

    pub fn with_cursor(cols: u16, rows: u16, col: u16, row: u16) -> Self {
        Self {
            cols,
            rows,
            cursor_col: col.min(cols.saturating_sub(1)),
            cursor_row: row.min(rows.saturating_sub(1)),
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            screen: vec![vec![' '; usize::from(cols)]; usize::from(rows)],
            scrollback: Vec::new(),
            raw_stream: Vec::new(),
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        (self.cols, self.rows, self.scroll_top) = (cols, rows, 0);
        self.scroll_bottom = rows.saturating_sub(1);
        self.cursor_col = self.cursor_col.min(cols.saturating_sub(1));
        self.cursor_row = self.cursor_row.min(rows.saturating_sub(1));
        self.screen = vec![vec![' '; usize::from(cols)]; usize::from(rows)];
    }

    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw_stream
    }
    pub fn raw_output(&self) -> String {
        String::from_utf8_lossy(&self.raw_stream).into_owned()
    }
    pub fn clear_raw_output(&mut self) {
        self.raw_stream.clear();
    }
    pub fn scrollback(&self) -> &[String] {
        &self.scrollback
    }
    pub fn screen_lines(&self) -> Vec<String> {
        self.screen.iter().map(|r| row_to_string(r)).collect()
    }
    pub fn viewport_lines(&self, top: u16, height: u16) -> Vec<String> {
        let start = usize::from(top).min(self.screen.len());
        let end = start
            .saturating_add(usize::from(height))
            .min(self.screen.len());
        self.screen[start..end]
            .iter()
            .map(|r| row_to_string(r))
            .collect()
    }

    fn apply_bytes(&mut self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            match chars[i] {
                '\x1b' => {
                    i += 1;
                    match chars.get(i).copied() {
                        Some('[') => {
                            i += 1;
                            let start = i;
                            while i < chars.len() && !('@'..='~').contains(&chars[i]) {
                                i += 1;
                            }
                            if let Some(&cmd) = chars.get(i) {
                                let params: String = chars[start..i].iter().collect();
                                i += 1;
                                self.exec_csi(&params, cmd);
                            }
                        }
                        Some(']') => {
                            i += 1;
                            while i < chars.len() {
                                if chars[i] == '\x07' {
                                    i += 1;
                                    break;
                                }
                                if chars[i] == '\x1b' && chars.get(i + 1) == Some(&'\\') {
                                    i += 2;
                                    break;
                                }
                                i += 1;
                            }
                        }
                        Some('M') => {
                            i += 1;
                            self.reverse_index();
                        }
                        Some(_) => i += 1,
                        None => break,
                    }
                }
                '\r' => {
                    self.cursor_col = 0;
                    i += 1;
                }
                '\n' => {
                    self.line_feed();
                    i += 1;
                }
                ch => {
                    self.put_char(ch);
                    i += 1;
                }
            }
        }
    }

    fn exec_csi(&mut self, params: &str, cmd: char) {
        if self.rows == 0 || self.cols == 0 {
            return;
        }
        let mut nums = params.split(';').map(|s| s.parse::<u16>().ok());
        match cmd {
            'H' | 'f' => {
                let r = nums.next().flatten().unwrap_or(1).saturating_sub(1);
                let c = nums.next().flatten().unwrap_or(1).saturating_sub(1);
                self.cursor_row = r.min(self.rows.saturating_sub(1));
                self.cursor_col = c.min(self.cols.saturating_sub(1));
            }
            'r' => {
                if params.is_empty() {
                    (self.scroll_top, self.scroll_bottom) = (0, self.rows.saturating_sub(1));
                } else {
                    let top = nums.next().flatten().unwrap_or(1).saturating_sub(1);
                    let bot = nums.next().flatten().unwrap_or(self.rows).saturating_sub(1);
                    if top <= bot && bot < self.rows {
                        (self.scroll_top, self.scroll_bottom) = (top, bot);
                    }
                }
                (self.cursor_row, self.cursor_col) = (0, 0);
            }
            'K' => {
                if let Some(row) = self.screen.get_mut(usize::from(self.cursor_row)) {
                    let start = if params == "2" {
                        0
                    } else {
                        usize::from(self.cursor_col)
                    };
                    row.iter_mut().skip(start).for_each(|c| *c = ' ');
                }
            }
            'J' => {
                let start_row = usize::from(self.cursor_row);
                for (offset, row) in self.screen.iter_mut().skip(start_row).enumerate() {
                    let start = if offset == 0 {
                        usize::from(self.cursor_col)
                    } else {
                        0
                    };
                    row.iter_mut().skip(start).for_each(|c| *c = ' ');
                }
            }
            _ => {}
        }
    }

    fn line_feed(&mut self) {
        if self.cursor_row == self.scroll_bottom && !self.screen.is_empty() {
            let (top, bot) = (
                usize::from(self.scroll_top),
                usize::from(self.scroll_bottom).min(self.screen.len() - 1),
            );
            if top <= bot {
                let removed = self.screen.remove(top);
                if top == 0 {
                    self.scrollback.push(row_to_string(&removed));
                }
                self.screen.insert(bot, vec![' '; usize::from(self.cols)]);
            }
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.cursor_row == self.scroll_top && !self.screen.is_empty() {
            let (top, bot) = (
                usize::from(self.scroll_top),
                usize::from(self.scroll_bottom).min(self.screen.len() - 1),
            );
            if top <= bot {
                self.screen.remove(bot);
                self.screen.insert(top, vec![' '; usize::from(self.cols)]);
            }
        } else if self.cursor_row > 0 {
            self.cursor_row -= 1;
        }
    }

    fn put_char(&mut self, ch: char) {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
        if w == 0 || self.cols == 0 || self.rows == 0 {
            return;
        }
        if self.cursor_col.saturating_add(w) > self.cols {
            self.cursor_col = 0;
            self.line_feed();
        }
        let (r, c) = (usize::from(self.cursor_row), usize::from(self.cursor_col));
        if let Some(row) = self.screen.get_mut(r)
            && c < row.len()
        {
            row[c] = ch;
            for pad in 1..usize::from(w) {
                if let Some(slot) = row.get_mut(c + pad) {
                    *slot = '\0';
                }
            }
        }
        self.cursor_col = self.cursor_col.saturating_add(w);
    }
}

impl InlineBackend for TestInlineBackend {
    fn size(&self) -> io::Result<(u16, u16)> {
        Ok((self.cols, self.rows))
    }
    fn cursor_position(&mut self) -> io::Result<(u16, u16)> {
        Ok((self.cursor_col, self.cursor_row))
    }
    fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.raw_stream.extend_from_slice(bytes);
        self.apply_bytes(bytes);
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn row_to_string(row: &[char]) -> String {
    row.iter()
        .copied()
        .filter(|&c| c != '\0')
        .collect::<String>()
        .trim_end()
        .to_owned()
}
