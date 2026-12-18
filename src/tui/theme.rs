//! Ratatui theme adapter over [`crate::synergy::tokens::DesignTokens`].
//!
//! Converts terminal-independent sRGB/OKLCH tokens into `ratatui::style`
//! values for TrueColor, xterm-256, and `NO_COLOR`/Mono terminals without
//! relying on legacy named terminal palette colors.

use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;

use crate::synergy::ConnectionPhase;
use crate::synergy::tokens::{
    AccentToken, ColorDepth, DesignTokens, ResolvedColor, Rgb, ThemeMode, detect_color_depth,
};

/// Semantic status tone for pane headers, agent dots, and tab indicators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StatusTone {
    Idle,
    Running,
    WaitingApproval,
    Ok,
    Warn,
    Error,
    Info,
    Disconnected,
    Reconnecting,
}

impl StatusTone {
    /// Map a transport-agnostic [`ConnectionPhase`] onto a visual tone.
    pub const fn from_connection_phase(phase: ConnectionPhase) -> Self {
        match phase {
            ConnectionPhase::Connected => Self::Ok,
            ConnectionPhase::Connecting | ConnectionPhase::Handshaking => Self::Info,
            ConnectionPhase::HostKeyPrompt => Self::WaitingApproval,
            ConnectionPhase::Reconnecting { .. } => Self::Reconnecting,
            ConnectionPhase::Disconnected => Self::Disconnected,
            ConnectionPhase::Failed => Self::Error,
        }
    }
}

/// Visual role of a compact chrome pill or badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BadgeKind {
    Attention,
    Ssh,
    Env,
    Branch,
    BranchDirty,
    Mode,
    Cwd,
    Ok,
    Warn,
    Error,
    Info,
    Action,
}

/// Ratatui-ready theme resolved from [`DesignTokens`] for a specific mode and depth.
#[derive(Clone, Debug, PartialEq)]
pub struct TuiTheme {
    mode: ThemeMode,
    depth: ColorDepth,
    tokens: DesignTokens,
}

impl Default for TuiTheme {
    fn default() -> Self {
        Self::new(ThemeMode::Dark, ColorDepth::TrueColor)
    }
}

impl TuiTheme {
    /// Build a theme for the given polarity and terminal color depth.
    pub fn new(mode: ThemeMode, depth: ColorDepth) -> Self {
        Self {
            mode,
            depth,
            tokens: DesignTokens::for_mode(mode),
        }
    }

    /// Build a theme by probing `COLORTERM`, `TERM`, and `NO_COLOR`.
    pub fn from_env(mode: ThemeMode) -> Self {
        let colorterm = std::env::var("COLORTERM").ok();
        let term = std::env::var("TERM").ok();
        let no_color = std::env::var("NO_COLOR").ok();
        let depth = detect_color_depth(colorterm.as_deref(), term.as_deref(), no_color.as_deref());
        Self::new(mode, depth)
    }

    /// Active polarity (`Dark` or `Light`).
    pub const fn mode(&self) -> ThemeMode {
        self.mode
    }

    /// Active terminal color capability (`TrueColor`, `Ansi256`, or `Mono`).
    pub const fn depth(&self) -> ColorDepth {
        self.depth
    }

    /// Underlying pure design tokens.
    pub const fn tokens(&self) -> &DesignTokens {
        &self.tokens
    }

    /// Explicitly switch polarity and recompute tokens.
    pub fn set_mode(&mut self, mode: ThemeMode) {
        self.mode = mode;
        self.tokens = DesignTokens::for_mode(mode);
    }

    /// Flip between Dark and Light polarity and return the new mode.
    pub fn toggle_mode(&mut self) -> ThemeMode {
        let next = match self.mode {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
        };
        self.set_mode(next);
        next
    }

    /// Return a copy of this theme adapted to a different [`ColorDepth`].
    pub fn with_depth(&self, depth: ColorDepth) -> Self {
        Self::new(self.mode, depth)
    }

    /// Convert a [`ResolvedColor`] into a Ratatui [`Color`].
    pub const fn resolved_to_color(color: ResolvedColor) -> Color {
        match color {
            ResolvedColor::Rgb(r, g, b) => Color::Rgb(r, g, b),
            ResolvedColor::Ansi256(idx) => Color::Indexed(idx),
            ResolvedColor::Default => Color::Reset,
        }
    }

    /// Resolve an arbitrary token RGB color for the active color depth.
    pub fn resolve_color(&self, rgb: Rgb) -> Color {
        Self::resolved_to_color(self.tokens.resolve(rgb, self.depth))
    }

    /// Workspace OKLCH accent color by index (wraps modulo 6).
    pub fn accent_color(&self, idx: usize) -> Color {
        Self::resolved_to_color(self.tokens.resolve_accent(idx, self.depth))
    }

    /// Workspace OKLCH accent color by named token.
    pub fn accent_token_color(&self, token: AccentToken) -> Color {
        self.resolve_color(self.tokens.accent_token(token))
    }

    /// Background style for the outer window gutter.
    pub fn window_style(&self) -> Style {
        self.surface_pair(self.tokens.text, self.tokens.bg_window)
    }

    /// Background style for the Layer-1 workspace bar.
    pub fn rail_style(&self) -> Style {
        self.surface_pair(self.tokens.text_secondary, self.tokens.bg_rail)
    }

    /// Background style for the Layer-2 page/worktree strip.
    pub fn l2_style(&self) -> Style {
        self.surface_pair(self.tokens.text_secondary, self.tokens.bg_l2)
    }

    /// Background style for the primary canvas surface.
    pub fn canvas_style(&self) -> Style {
        self.surface_pair(self.tokens.text, self.tokens.bg_canvas)
    }

    /// Background style for standard pane surfaces.
    pub fn surface_style(&self) -> Style {
        self.surface_pair(self.tokens.text, self.tokens.bg_surface)
    }

    /// Background style for floating popovers and tooltips.
    pub fn elevated_style(&self) -> Style {
        self.surface_pair(self.tokens.text, self.tokens.bg_elevated)
    }

    /// Hover highlight style.
    pub fn hover_style(&self) -> Style {
        self.surface_pair(self.tokens.text, self.tokens.hover)
    }

    /// Connector glyph (`└`) style linking Layer-1 to Layer-2.
    pub fn connector_style(&self) -> Style {
        let mut s = Style::default().fg(self.resolve_color(self.tokens.hairline_strong));
        if self.depth != ColorDepth::Mono {
            s = s.bg(self.resolve_color(self.tokens.bg_l2));
        } else {
            s = s.add_modifier(Modifier::DIM);
        }
        s
    }

    /// Border style for focused vs unfocused panes.
    pub fn border_style(&self, focused: bool) -> Style {
        let color = if focused {
            self.tokens.focus_ring
        } else {
            self.tokens.hairline_strong
        };
        let mut style = Style::default().fg(self.resolve_color(color));
        if self.depth != ColorDepth::Mono {
            style = style.bg(self.resolve_color(self.tokens.bg_surface));
        }
        if focused {
            style = style.add_modifier(Modifier::BOLD);
        } else if self.depth == ColorDepth::Mono {
            style = style.add_modifier(Modifier::DIM);
        }
        style
    }

    /// Pane header title style matching focused contrast vs dimmed inactive text.
    pub fn pane_title_style(&self, focused: bool) -> Style {
        if focused {
            self.surface_pair(self.tokens.text, self.tokens.bg_surface)
                .add_modifier(Modifier::BOLD)
        } else {
            let mut style =
                self.surface_pair(self.tokens.inactive_header_text(), self.tokens.bg_surface);
            if self.depth == ColorDepth::Mono {
                style = style.add_modifier(Modifier::DIM);
            }
            style
        }
    }

    /// Semantic status indicator style.
    pub fn status_style(&self, status: StatusTone) -> Style {
        let (fg, modifier) = match status {
            StatusTone::Idle => (self.tokens.text_muted, Modifier::empty()),
            StatusTone::Running => (self.tokens.info, Modifier::BOLD),
            StatusTone::WaitingApproval => (self.tokens.warn, Modifier::BOLD),
            StatusTone::Ok => (self.tokens.ok, Modifier::empty()),
            StatusTone::Warn | StatusTone::Reconnecting => (self.tokens.warn, Modifier::empty()),
            StatusTone::Error => (self.tokens.error, Modifier::BOLD),
            StatusTone::Info => (self.tokens.info, Modifier::empty()),
            StatusTone::Disconnected => (self.tokens.text_muted, Modifier::DIM),
        };
        let mut style = Style::default()
            .fg(self.resolve_color(fg))
            .add_modifier(modifier);
        if self.depth == ColorDepth::Mono
            && matches!(status, StatusTone::Error | StatusTone::WaitingApproval)
        {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        style
    }

    /// Styled pill/badge for Layer-1/Layer-2 metadata chips.
    pub fn badge_style(&self, kind: BadgeKind) -> Style {
        let (fg, bg, modifier) = match kind {
            BadgeKind::Attention => (self.tokens.error, self.tokens.badge_bg, Modifier::BOLD),
            BadgeKind::Ssh => (
                self.tokens.info,
                self.tokens.info.over(0.16, self.tokens.bg_rail),
                Modifier::BOLD,
            ),
            BadgeKind::Env => (
                self.tokens.warn,
                self.tokens.warn.over(0.16, self.tokens.bg_rail),
                Modifier::BOLD,
            ),
            BadgeKind::Branch => (
                self.tokens.text_secondary,
                self.tokens.bg_surface,
                Modifier::empty(),
            ),
            BadgeKind::BranchDirty => (self.tokens.warn, self.tokens.bg_surface, Modifier::BOLD),
            BadgeKind::Mode => (
                self.tokens.accent,
                self.tokens.accent.over(0.16, self.tokens.bg_l2),
                Modifier::BOLD,
            ),
            BadgeKind::Cwd => (self.tokens.text_muted, self.tokens.bg_l2, Modifier::empty()),
            BadgeKind::Ok => (self.tokens.ok, self.tokens.ok_bg, Modifier::empty()),
            BadgeKind::Warn => (self.tokens.warn, self.tokens.warn_bg, Modifier::empty()),
            BadgeKind::Error => (self.tokens.error, self.tokens.error_bg, Modifier::BOLD),
            BadgeKind::Info => (
                self.tokens.info,
                self.tokens.info.over(0.16, self.tokens.bg_canvas),
                Modifier::empty(),
            ),
            BadgeKind::Action => (
                self.tokens.text_secondary,
                self.tokens.hover,
                Modifier::empty(),
            ),
        };
        let mut style = self.surface_pair(fg, bg).add_modifier(modifier);
        if self.depth == ColorDepth::Mono && matches!(kind, BadgeKind::Attention | BadgeKind::Mode)
        {
            style = style.add_modifier(Modifier::REVERSED);
        }
        style
    }

    /// Style for Layer-1/Layer-2 tabs across active, hovered, and idle states.
    pub fn tab_style(&self, active: bool, hovered: bool) -> Style {
        if active {
            let mut style = self
                .surface_pair(self.tokens.text, self.tokens.selected)
                .add_modifier(Modifier::BOLD);
            if self.depth == ColorDepth::Mono {
                style = style.add_modifier(Modifier::REVERSED);
            }
            style
        } else if hovered {
            let mut style = self.surface_pair(self.tokens.text, self.tokens.hover);
            if self.depth == ColorDepth::Mono {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            style
        } else {
            self.surface_pair(self.tokens.text_secondary, self.tokens.bg_l2)
        }
    }

    /// Neutral chip style for path, counter, and secondary metadata pills.
    pub fn chip_style(&self) -> Style {
        self.surface_pair(self.tokens.text_secondary, self.tokens.bg_surface)
    }

    /// Muted/secondary hint text style.
    pub fn dim_style(&self) -> Style {
        let mut style = Style::default().fg(self.resolve_color(self.tokens.text_muted));
        if self.depth == ColorDepth::Mono {
            style = style.add_modifier(Modifier::DIM);
        }
        style
    }

    /// Semantic error foreground style.
    pub fn error_style(&self) -> Style {
        let mut style = Style::default()
            .fg(self.resolve_color(self.tokens.error))
            .add_modifier(Modifier::BOLD);
        if self.depth == ColorDepth::Mono {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        style
    }

    /// Semantic success foreground style.
    pub fn ok_style(&self) -> Style {
        Style::default().fg(self.resolve_color(self.tokens.ok))
    }

    /// Semantic warning foreground style.
    pub fn warn_style(&self) -> Style {
        Style::default().fg(self.resolve_color(self.tokens.warn))
    }

    /// Inline rename editor text style.
    pub fn rename_input_style(&self) -> Style {
        let mut style = self
            .surface_pair(self.tokens.text, self.tokens.bg_elevated)
            .add_modifier(Modifier::BOLD);
        if self.depth == ColorDepth::Mono {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        style
    }

    /// Select the appropriate pane border set for focus and Unicode capability.
    pub const fn pane_border_set(focused: bool, unicode: bool) -> border::Set<'static> {
        if !unicode {
            ascii_border_set()
        } else if focused {
            heavy_focus_border_set()
        } else {
            rounded_border_set()
        }
    }

    fn surface_pair(&self, fg: Rgb, bg: Rgb) -> Style {
        let style = Style::default().fg(self.resolve_color(fg));
        if self.depth == ColorDepth::Mono {
            style
        } else {
            style.bg(self.resolve_color(bg))
        }
    }
}

/// Crisp rounded Unicode border set (`╭─╮│╰─╯`) for resting panes and cards.
pub const fn rounded_border_set() -> border::Set<'static> {
    border::ROUNDED
}

/// Crisp heavy Unicode border set (`┏━┓┃┗━┛`) for the focused pane ring.
pub const fn heavy_focus_border_set() -> border::Set<'static> {
    border::THICK
}

/// Plain ASCII fallback border set (`+-+|`) for non-Unicode terminals.
pub const fn ascii_border_set() -> border::Set<'static> {
    border::Set {
        top_left: "+",
        top_right: "+",
        bottom_left: "+",
        bottom_right: "+",
        vertical_left: "|",
        vertical_right: "|",
        horizontal_top: "-",
        horizontal_bottom: "-",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truecolor_and_ansi256_match_design_tokens() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let tokens = DesignTokens::for_mode(mode);
            let tc = TuiTheme::new(mode, ColorDepth::TrueColor);
            let c256 = TuiTheme::new(mode, ColorDepth::Ansi256);
            let mono = TuiTheme::new(mode, ColorDepth::Mono);

            assert_eq!(
                tc.border_style(true).fg,
                Some(Color::Rgb(
                    tokens.focus_ring.0,
                    tokens.focus_ring.1,
                    tokens.focus_ring.2
                ))
            );
            assert_eq!(
                c256.border_style(true).fg,
                Some(Color::Indexed(tokens.focus_ring.to_ansi256()))
            );
            assert_eq!(mono.border_style(true).fg, Some(Color::Reset));
            assert!(
                mono.tab_style(true, false)
                    .add_modifier
                    .contains(Modifier::REVERSED)
            );
            assert!(
                tc.pane_title_style(true)
                    .add_modifier
                    .contains(Modifier::BOLD)
            );
            assert!(
                !tc.pane_title_style(false)
                    .add_modifier
                    .contains(Modifier::BOLD)
            );
        }
    }

    #[test]
    fn toggle_mode_flips_between_dark_and_light_tokens() {
        let mut theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        assert_eq!(theme.mode(), ThemeMode::Dark);
        let dark_canvas = theme.canvas_style().bg;

        assert_eq!(theme.toggle_mode(), ThemeMode::Light);
        assert_eq!(theme.mode(), ThemeMode::Light);
        assert_ne!(theme.canvas_style().bg, dark_canvas);

        assert_eq!(theme.toggle_mode(), ThemeMode::Dark);
        assert_eq!(theme.canvas_style().bg, dark_canvas);
    }

    #[test]
    fn accent_palette_wraps_six_distinct_colors() {
        let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        let colors: Vec<_> = (0..6).map(|i| theme.accent_color(i)).collect();
        for i in 0..6 {
            for j in (i + 1)..6 {
                assert_ne!(colors[i], colors[j], "accent {i} and {j} must differ");
            }
        }
        assert_eq!(theme.accent_color(0), theme.accent_color(6));
    }

    #[test]
    fn semantic_styles_and_connection_phase_mapping() {
        let theme = TuiTheme::new(ThemeMode::Dark, ColorDepth::TrueColor);
        assert_eq!(
            theme.ok_style().fg,
            Some(theme.resolve_color(theme.tokens().ok))
        );
        assert_eq!(
            theme.warn_style().fg,
            Some(theme.resolve_color(theme.tokens().warn))
        );
        assert_eq!(
            theme.error_style().fg,
            Some(theme.resolve_color(theme.tokens().error))
        );
        assert_eq!(
            StatusTone::from_connection_phase(ConnectionPhase::Connected),
            StatusTone::Ok
        );
        assert_eq!(
            StatusTone::from_connection_phase(ConnectionPhase::Reconnecting {
                attempt: 2,
                next_retry_ms: 4_000,
            }),
            StatusTone::Reconnecting
        );
        assert_eq!(
            StatusTone::from_connection_phase(ConnectionPhase::HostKeyPrompt),
            StatusTone::WaitingApproval
        );
        assert_eq!(
            StatusTone::from_connection_phase(ConnectionPhase::Failed),
            StatusTone::Error
        );
        assert_eq!(
            theme.badge_style(BadgeKind::Attention).fg,
            Some(theme.resolve_color(theme.tokens().error))
        );
        assert_eq!(
            theme.chip_style().fg,
            Some(theme.resolve_color(theme.tokens().text_secondary))
        );
        assert_eq!(
            theme.dim_style().fg,
            Some(theme.resolve_color(theme.tokens().text_muted))
        );
    }

    #[test]
    fn border_sets_provide_rounded_heavy_and_ascii_glyphs() {
        assert_eq!(rounded_border_set().top_left, "╭");
        assert_eq!(heavy_focus_border_set().top_left, "┏");
        assert_eq!(ascii_border_set().top_left, "+");
        assert_eq!(TuiTheme::pane_border_set(true, true).top_left, "┏");
        assert_eq!(TuiTheme::pane_border_set(false, true).top_left, "╭");
        assert_eq!(TuiTheme::pane_border_set(true, false).top_left, "+");
    }

    #[test]
    fn from_env_constructs_valid_theme() {
        let theme = TuiTheme::from_env(ThemeMode::Dark);
        assert_eq!(theme.mode(), ThemeMode::Dark);
        assert!(matches!(
            theme.depth(),
            ColorDepth::TrueColor | ColorDepth::Ansi256 | ColorDepth::Mono
        ));
        let ansi = theme.with_depth(ColorDepth::Ansi256);
        assert_eq!(ansi.depth(), ColorDepth::Ansi256);
        assert!(matches!(
            ansi.status_style(StatusTone::Info).fg,
            Some(Color::Indexed(_))
        ));
    }
}
