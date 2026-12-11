//! Dark cockpit palette and shared styles.

use ratatui::style::{Color, Modifier, Style};

use crate::app::Mode;

/// Product wordmark rendered in the header.
pub const BRAND: &str = "TERMUXDECK";

/// Build a [`Color::Rgb`] from a `0xRRGGBB` literal in const context.
const fn rgb(hex: u32) -> Color {
    Color::Rgb(
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
    )
}

/// Dark slate palette shared by every cockpit pane.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    /// Application background.
    pub bg: Color,
    /// Pane/panel background, one step above [`Theme::bg`].
    pub panel: Color,
    /// Inactive pane border.
    pub border: Color,
    /// Border of the focused pane.
    pub border_active: Color,
    /// Primary text.
    pub text: Color,
    /// Secondary text, hints and inactive chrome.
    pub dim: Color,
    /// Interactive accent, same hue as [`Theme::border_active`].
    pub accent: Color,
    /// Success / running.
    pub ok: Color,
    /// Warning / editing.
    pub warn: Color,
    /// Error / destructive.
    pub danger: Color,
    /// Highlight for drivers, hub and tags.
    pub magenta: Color,
}

impl Theme {
    /// The cockpit palette: `#111318` background with a `#58a6ff` accent.
    pub const fn dark() -> Self {
        Self {
            bg: rgb(0x11_13_18),
            panel: rgb(0x16_19_20),
            border: rgb(0x2b_31_3e),
            border_active: rgb(0x58_a6_ff),
            text: rgb(0xd8_de_e9),
            dim: rgb(0x7d_85_90),
            accent: rgb(0x58_a6_ff),
            ok: rgb(0x3f_b9_50),
            warn: rgb(0xd2_99_22),
            danger: rgb(0xf8_51_49),
            magenta: rgb(0xbc_8c_ff),
        }
    }

    /// Base application style (text on [`Theme::bg`]).
    pub fn base(&self) -> Style {
        Style::default().fg(self.text).bg(self.bg)
    }

    /// Pane content style (text on [`Theme::panel`]).
    pub fn pane(&self) -> Style {
        Style::default().fg(self.text).bg(self.panel)
    }

    /// Pane title style: bold accent when active, bold dim otherwise.
    pub fn title(&self, active: bool) -> Style {
        let fg = if active { self.border_active } else { self.dim };
        Style::default()
            .fg(fg)
            .bg(self.panel)
            .add_modifier(Modifier::BOLD)
    }

    /// Filled, reversed mode pill for the status bar.
    ///
    /// Normal is green, Edit amber, Busy accent-blue; the reversal turns the
    /// foreground colour into the pill background.
    pub fn mode_pill(&self, mode: Mode) -> Style {
        let fg = match mode {
            Mode::Normal => self.ok,
            Mode::Edit => self.warn,
            Mode::Busy => self.accent,
        };
        Style::default()
            .fg(fg)
            .add_modifier(Modifier::REVERSED | Modifier::BOLD)
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_palette_sanity() {
        let theme = Theme::dark();
        assert_ne!(theme.bg, theme.panel);
        assert_ne!(theme.bg, theme.text);
        assert_ne!(theme.panel, theme.border);
        assert_ne!(theme.text, theme.dim);
        assert_eq!(theme.accent, theme.border_active);
    }

    #[test]
    fn accents_are_distinct() {
        let theme = Theme::dark();
        let accents = [
            theme.accent,
            theme.ok,
            theme.warn,
            theme.danger,
            theme.magenta,
        ];
        for (i, left) in accents.iter().enumerate() {
            for right in accents.iter().skip(i + 1) {
                assert_ne!(left, right, "accent colours must be distinguishable");
            }
        }
    }

    #[test]
    fn base_and_pane_styles() {
        let theme = Theme::dark();
        let base = theme.base();
        assert_eq!(base.fg, Some(theme.text));
        assert_eq!(base.bg, Some(theme.bg));

        let pane = theme.pane();
        assert_eq!(pane.fg, Some(theme.text));
        assert_eq!(pane.bg, Some(theme.panel));
    }

    #[test]
    fn active_title_differs_and_is_bold() {
        let theme = Theme::dark();
        let active = theme.title(true);
        let inactive = theme.title(false);
        assert_ne!(active.fg, inactive.fg);
        assert_eq!(active.fg, Some(theme.border_active));
        assert_eq!(inactive.fg, Some(theme.dim));
        assert!(active.add_modifier.contains(Modifier::BOLD));
        assert!(inactive.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn mode_pills_use_status_colours() {
        let theme = Theme::dark();
        let normal = theme.mode_pill(Mode::Normal);
        let edit = theme.mode_pill(Mode::Edit);
        let busy = theme.mode_pill(Mode::Busy);

        assert_eq!(normal.fg, Some(theme.ok));
        assert_eq!(edit.fg, Some(theme.warn));
        assert_eq!(busy.fg, Some(theme.accent));
        assert_ne!(normal.fg, edit.fg);
        assert_ne!(edit.fg, busy.fg);
        for style in [normal, edit, busy] {
            assert!(style.add_modifier.contains(Modifier::REVERSED));
            assert!(style.add_modifier.contains(Modifier::BOLD));
        }
    }

    #[test]
    fn brand_wordmark() {
        assert_eq!(BRAND, "TERMUXDECK");
    }
}
