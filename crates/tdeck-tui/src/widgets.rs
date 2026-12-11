//! Reusable cockpit widgets (panes, tab strip, nav tree, setting rows, gauges, status bar).
//!
//! Every function here is pure and total: it never touches [`crate::app::App`] and
//! never panics on zero-sized areas or tiny widths.

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::theme::Theme;

/// Palette mirrors for widgets that do not receive a [`Theme`].
const ACCENT: Color = Color::Rgb(0x58, 0xa6, 0xff);
const DIM: Color = Color::Rgb(0x7d, 0x85, 0x90);
const TEXT: Color = Color::Rgb(0xd8, 0xde, 0xe9);
const OK: Color = Color::Rgb(0x3f, 0xb9, 0x50);
const WARN: Color = Color::Rgb(0xd2, 0x99, 0x22);

/// Hard cap for a pane title; titles wider than this are elided with `…`.
///
/// A [`Block`] has no access to its render area, so the title is capped here and
/// ratatui performs the final clip against the actual block width.
const PANE_TITLE_MAX: usize = 32;

/// A styled text fragment used to compose a line with a known display budget.
#[derive(Clone)]
struct Seg {
    text: String,
    style: Style,
}

impl Seg {
    fn new(text: impl Into<String>, style: Style) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }
}

/// Elide `text` to at most `max` characters, replacing the tail with `…`.
fn elide(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let mut out: String = chars[..max - 1].iter().collect();
    out.push('…');
    out
}

/// Render segments into a [`Line`], clipping (with an ellipsis) at `width` chars.
fn build_line(segs: &[Seg], width: usize) -> Line<'static> {
    let mut spans = Vec::with_capacity(segs.len());
    let mut remaining = width;
    for seg in segs {
        if remaining == 0 {
            break;
        }
        let chars: Vec<char> = seg.text.chars().collect();
        if chars.is_empty() {
            continue;
        }
        if chars.len() <= remaining {
            remaining -= chars.len();
            spans.push(Span::styled(seg.text.clone(), seg.style));
        } else {
            let keep = remaining.saturating_sub(1);
            let mut text: String = chars[..keep].iter().collect();
            text.push('…');
            spans.push(Span::styled(text, seg.style));
            remaining = 0;
        }
    }
    Line::from(spans)
}

/// Display width of a hint pair as rendered by [`hint_segments`].
fn hint_width(key: &str, action: &str) -> usize {
    key.chars().count() + if action.is_empty() { 0 } else { 1 + action.chars().count() }
}

/// Build `key` + ` action` hint segments.
fn hint_segments(hints: &[(&str, &str)], theme: &Theme) -> Vec<Seg> {
    let key_style = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let action_style = Style::default().fg(theme.dim);
    let mut segs = Vec::new();
    for (index, (key, action)) in hints.iter().enumerate() {
        if index > 0 {
            segs.push(Seg::new("  ", action_style));
        }
        segs.push(Seg::new(*key, key_style));
        if !action.is_empty() {
            segs.push(Seg::new(format!(" {action}"), action_style));
        }
    }
    segs
}

/// Wrap the hint list across as many lines as needed, never exceeding `width`.
fn wrap_hints(hints: &[(&str, &str)], width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut segs: Vec<Seg> = Vec::new();
    let mut used = 0usize;
    let key_style = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let action_style = Style::default().fg(theme.dim);

    for (key, action) in hints {
        let width_needed = hint_width(key, action);
        let separator = if segs.is_empty() { 0 } else { 2 };
        if !segs.is_empty() && used + separator + width_needed > width {
            lines.push(build_line(&segs, width));
            segs.clear();
            used = 0;
        }
        if !segs.is_empty() {
            segs.push(Seg::new("  ", action_style));
            used += 2;
        }
        segs.push(Seg::new(*key, key_style));
        used += key.chars().count();
        if !action.is_empty() {
            segs.push(Seg::new(format!(" {action}"), action_style));
            used += 1 + action.chars().count();
        }
    }

    if !segs.is_empty() || lines.is_empty() {
        lines.push(build_line(&segs, width));
    }
    lines
}

/// Centre a `width × height` rectangle inside `area`, clamping to its bounds.
fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x.saturating_add(area.width.saturating_sub(width) / 2),
        y: area.y.saturating_add(area.height.saturating_sub(height) / 2),
        width,
        height,
    }
}

/// Reverse-video pill style for a status-bar mode label.
fn pill_style(label: &str, theme: &Theme) -> Style {
    let fg = match label.to_ascii_uppercase().as_str() {
        "NORMAL" => theme.ok,
        "EDIT" => theme.warn,
        "BUSY" => theme.accent,
        _ => theme.accent,
    };
    Style::default()
        .fg(fg)
        .add_modifier(Modifier::REVERSED | Modifier::BOLD)
}

/// Bordered pane with a title on the top border.
pub fn pane(title: &str, active: bool, theme: &Theme) -> Block<'static> {
    let border_style = if active {
        Style::default()
            .fg(theme.border_active)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.border)
    };
    let title_text = elide(title, PANE_TITLE_MAX);
    Block::bordered()
        .border_style(border_style)
        .title(Line::from(Span::styled(title_text, theme.title(active))))
        .title_alignment(Alignment::Left)
        .style(theme.pane())
}

/// `[1] Launch & Games  [2] Containers …` strip, elided to `width`.
pub fn tab_strip(tabs: &[(u8, &str)], active: usize, width: u16) -> Line<'static> {
    let width = width as usize;
    if width == 0 {
        return Line::default();
    }
    let mut segs = Vec::with_capacity(tabs.len() * 2);
    for (index, (number, title)) in tabs.iter().enumerate() {
        if index > 0 {
            segs.push(Seg::new("  ", Style::default().fg(DIM)));
        }
        let style = if index == active {
            Style::default()
                .fg(ACCENT)
                .add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default().fg(DIM)
        };
        segs.push(Seg::new(format!("[{number}] {title}"), style));
    }
    build_line(&segs, width)
}

/// Navigation tree row with expand marker, running dot and optional count.
pub fn tree_row(
    label: &str,
    count: Option<usize>,
    active: bool,
    running: Option<bool>,
    theme: &Theme,
) -> Line<'static> {
    let marker_style = if active {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.dim)
    };
    let mut segs = vec![
        Seg::new(if active { "▾" } else { "▸" }, marker_style),
        Seg::new(" ", Style::default().fg(theme.dim)),
    ];
    if let Some(running) = running {
        let (dot, style) = if running {
            ("●", Style::default().fg(theme.ok))
        } else {
            ("○", Style::default().fg(theme.dim))
        };
        segs.push(Seg::new(dot, style));
        segs.push(Seg::new(" ", Style::default().fg(theme.dim)));
    }
    let label_style = if active {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text)
    };
    segs.push(Seg::new(label, label_style));
    if let Some(count) = count {
        segs.push(Seg::new(format!(" ({count})"), Style::default().fg(theme.dim)));
    }
    Line::from(
        segs.into_iter()
            .map(|seg| Span::styled(seg.text, seg.style))
            .collect::<Vec<_>>(),
    )
}

/// One settings row: gutter, left label, right-aligned value.
pub fn setting_row(
    label: &str,
    value: &str,
    kind: &str,
    selected: bool,
    width: u16,
) -> Line<'static> {
    // The row is allowed to be narrow, but keep enough room to stay legible.
    let max = width.max(8) as usize;
    let content = max.saturating_sub(2); // gutter + separating space
    let value_room = content.saturating_sub(2).max(1).min(content);
    let value_text = elide(value, value_room);
    let label_room = content
        .saturating_sub(value_text.chars().count())
        .saturating_sub(1);
    let label_text = elide(label, label_room);
    let pad = content.saturating_sub(label_text.chars().count() + value_text.chars().count());

    let selected_modifier = if selected {
        Modifier::REVERSED | Modifier::BOLD
    } else {
        Modifier::empty()
    };
    let gutter_style = if selected {
        Style::default()
            .fg(ACCENT)
            .add_modifier(selected_modifier)
    } else {
        Style::default().fg(DIM)
    };
    let label_style = if selected {
        Style::default()
            .fg(ACCENT)
            .add_modifier(selected_modifier)
    } else {
        Style::default().fg(TEXT)
    };
    let value_color = match kind {
        "toggle" => {
            if value.contains('✓') || value.eq_ignore_ascii_case("on") {
                OK
            } else {
                WARN
            }
        }
        "choice" | "number" => ACCENT,
        "action" => WARN,
        _ => TEXT,
    };
    let value_style = Style::default()
        .fg(value_color)
        .add_modifier(selected_modifier);
    let gap_style = if selected {
        Style::default()
            .fg(ACCENT)
            .add_modifier(selected_modifier)
    } else {
        Style::default()
    };

    let segs = vec![
        Seg::new(if selected { "▌" } else { " " }, gutter_style),
        Seg::new(" ", Style::default()),
        Seg::new(label_text, label_style),
        Seg::new(" ".repeat(pad), gap_style),
        Seg::new(value_text, value_style),
    ];
    build_line(&segs, max)
}

/// Toggle glyph: `[✓]` when on, `[ ]` when off.
pub fn toggle_mark(on: bool) -> &'static str {
    if on {
        "[✓]"
    } else {
        "[ ]"
    }
}

/// Choice value wrapper: `< value >`.
pub fn choice(value: &str) -> String {
    format!("< {value} >")
}

/// ASCII/Unicode progress bar: `████░░░░`.
pub fn progress_bar(ratio: f64, width: u16) -> String {
    let width = width as usize;
    if width == 0 {
        return String::new();
    }
    let ratio = if ratio.is_nan() {
        0.0
    } else {
        ratio.clamp(0.0, 1.0)
    };
    let filled = ((ratio * width as f64).round() as usize).min(width);
    let mut out = String::with_capacity(width * 3);
    out.push_str(&"█".repeat(filled));
    out.push_str(&"░".repeat(width - filled));
    out
}

/// `RAM ███░░░ 55%` gauge line padded/clipped to `width`.
pub fn gauge_line(label: &str, ratio: f64, text: &str, width: u16) -> Line<'static> {
    let width = width as usize;
    if width == 0 {
        return Line::default();
    }
    let label_len = label.chars().count();
    let text_len = text.chars().count();
    let fixed = label_len + 1 + if text_len > 0 { text_len + 1 } else { 0 };
    let bar_width = width.saturating_sub(fixed).max(1) as u16;
    let bar = progress_bar(ratio, bar_width);

    let mut segs = vec![
        Seg::new(
            label,
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Seg::new(" ", Style::default()),
        Seg::new(bar, Style::default().fg(OK)),
    ];
    if !text.is_empty() {
        segs.push(Seg::new(" ", Style::default()));
        segs.push(Seg::new(text, Style::default().fg(DIM)));
    }
    build_line(&segs, width)
}

/// Bottom status bar: one wide line or two narrow lines, never wider than `width`.
pub fn status_bar(
    mode_label: &str,
    target: &str,
    hints: &[(&str, &str)],
    width: u16,
    narrow: bool,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let width = width as usize;
    if width == 0 {
        return vec![Line::default()];
    }

    let pill = format!(" {mode_label} ");
    let pill_len = pill.chars().count();
    let pill = Seg::new(pill, pill_style(mode_label, theme));

    if narrow || width < 80 {
        // Too narrow for anything but the mode pill.
        if width < 24 {
            return vec![build_line(&[pill], width)];
        }

        let mut first = vec![pill, Seg::new(" ", Style::default())];
        let target_room = width.saturating_sub(pill_len + 1);
        first.push(Seg::new(elide(target, target_room), Style::default().fg(theme.text)));
        let mut lines = vec![build_line(&first, width)];

        lines.extend(wrap_hints(hints, width, theme));
        if lines.len() < 2 {
            lines.push(Line::default());
        }
        return lines;
    }

    let hints_width = hints
        .iter()
        .map(|(key, action)| hint_width(key, action))
        .sum::<usize>()
        + 2 * hints.len().saturating_sub(1);
    let can_show_hints = !hints.is_empty() && pill_len + hints_width + 1 < width;

    let mut segs = vec![pill, Seg::new(" ", Style::default())];
    if can_show_hints {
        let target_room = width - pill_len - 1 - hints_width - 1;
        let target_text = elide(target, target_room);
        let used = pill_len + 1 + target_text.chars().count();
        let pad = width.saturating_sub(used + hints_width);
        segs.push(Seg::new(target_text, Style::default().fg(theme.text)));
        segs.push(Seg::new(" ".repeat(pad), Style::default()));
        segs.extend(hint_segments(hints, theme));
    } else {
        let target_room = width.saturating_sub(pill_len + 1);
        segs.push(Seg::new(elide(target, target_room), Style::default().fg(theme.text)));
    }
    vec![build_line(&segs, width)]
}

/// A dim, italic call-to-action for empty lists.
pub fn empty_state(text: &str, theme: &Theme) -> Line<'static> {
    Line::from(Span::styled(
        text.to_string(),
        Style::default()
            .fg(theme.dim)
            .add_modifier(Modifier::ITALIC),
    ))
}

/// Grouped keybinding line for the help overlay.
fn help_line(group: &str, body: &str, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!("{group:<9}"),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(body.to_string(), Style::default().fg(theme.dim)),
    ])
}

/// Centred help dialog listing every global binding.
pub fn help_overlay(frame: &mut Frame, theme: &Theme) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    let popup = centered(area, area.width.min(60), area.height.min(18));
    if popup.width == 0 || popup.height == 0 {
        return;
    }
    frame.render_widget(Clear, popup);

    let block = Block::bordered()
        .border_style(Style::default().fg(theme.border_active))
        .title(Line::from(Span::styled(
            " Keybindings ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )))
        .title_alignment(Alignment::Left)
        .style(theme.pane());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let lines = vec![
        help_line("Global", "q quit · ? help · z sidebar", theme),
        help_line("Panes", "Tab/BackTab cycle · 1-5 tabs", theme),
        help_line(
            "Nav",
            "j/k/↑↓ move · h/l left/right · Enter open · Space toggle",
            theme,
        ),
        help_line("Tabs", "t tweaks · r refresh", theme),
        help_line("Actions", "K kill wine · d doctor", theme),
        help_line("Overlays", "Esc close · Enter apply", theme),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .style(theme.pane())
            .wrap(Wrap { trim: false }),
        inner,
    );
}

/// Centred destructive-action confirmation dialog.
pub fn confirm_dialog(frame: &mut Frame, title: &str, prompt: &str, theme: &Theme) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    let popup = centered(area, area.width.min(50), area.height.min(7));
    if popup.width == 0 || popup.height == 0 {
        return;
    }
    frame.render_widget(Clear, popup);

    let block = Block::bordered()
        .border_style(Style::default().fg(theme.danger))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            Style::default()
                .fg(theme.danger)
                .add_modifier(Modifier::BOLD),
        )))
        .title_alignment(Alignment::Left)
        .style(theme.pane());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let lines = vec![
        Line::from(Span::styled(
            prompt.to_string(),
            Style::default().fg(theme.text),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "y",
                Style::default().fg(theme.ok).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" confirm · ", Style::default().fg(theme.dim)),
            Span::styled(
                "n/Esc",
                Style::default()
                    .fg(theme.warn)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" cancel", Style::default().fg(theme.dim)),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .style(theme.pane())
            .wrap(Wrap { trim: true }),
        inner,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::buffer::Buffer;
    use ratatui::widgets::Widget;

    const TABS: [(u8, &str); 5] = [
        (1, "Launch & Games"),
        (2, "Containers"),
        (3, "Drivers & Hub"),
        (4, "Settings & Tweaks"),
        (5, "Logs"),
    ];

    const HINTS: [(&str, &str); 7] = [
        ("Tab", "pane"),
        ("1-5", "view"),
        ("↑↓/jk", "nav"),
        ("Enter", "launch"),
        ("t", "tweaks"),
        ("z", "sidebar"),
        ("q", "quit"),
    ];

    #[test]
    fn status_bar_never_exceeds_width() {
        let theme = Theme::dark();
        for width in [20u16, 32, 50, 79, 80, 120] {
            for narrow in [false, true] {
                let lines = status_bar(
                    "NORMAL",
                    "default · turnip · dxvk",
                    &HINTS,
                    width,
                    narrow,
                    &theme,
                );
                assert!(!lines.is_empty(), "width {width} narrow {narrow}");
                for line in &lines {
                    assert!(
                        line.width() <= width as usize,
                        "width {width} narrow {narrow}: line width {}",
                        line.width()
                    );
                }
            }
        }
    }

    #[test]
    fn status_bar_narrow_has_two_lines() {
        let theme = Theme::dark();
        let hints = [("Tab", "pane"), ("1-5", "view"), ("?", "help")];
        let lines = status_bar("NORMAL", "default · turnip", &hints, 80, true, &theme);
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|line| line.width() <= 80));
    }

    #[test]
    fn tab_strip_fits_and_elides() {
        for width in [0u16, 1, 5, 30, 50, 200] {
            let line = tab_strip(&TABS, 0, width);
            assert!(
                line.width() <= width as usize,
                "width {width}: line width {}",
                line.width()
            );
        }
        let narrow = tab_strip(&TABS, 0, 30);
        assert!(narrow.width() <= 30);
        assert!(narrow.to_string().contains('…'));
        let wide = tab_strip(&TABS, 0, 200);
        assert!(wide.width() > 30);
    }

    #[test]
    fn gauge_line_clamps_ratio() {
        for ratio in [-1.0, -0.5, 0.0, 0.5, 1.0, 2.0, f64::NAN] {
            let line = gauge_line("RAM", ratio, "55%", 40);
            assert!(!line.spans.is_empty());
            assert!(line.width() <= 40);
        }
        let low = gauge_line("RAM", -5.0, "", 20).to_string();
        assert!(!low.contains('█'));
        let high = gauge_line("RAM", 5.0, "", 20).to_string();
        assert!(!high.contains('░'));
    }

    #[test]
    fn pane_title_is_elided() {
        let theme = Theme::dark();
        let title = "settings for the default container and every game profile";
        let block = pane(title, true, &theme);
        let area = Rect::new(0, 0, 80, 3);
        let mut buffer = Buffer::empty(area);
        block.render(area, &mut buffer);
        let top: String = (0..80)
            .map(|x| {
                buffer
                    .cell((x, 0))
                    .map(|cell| cell.symbol().to_string())
                    .unwrap_or_default()
            })
            .collect();
        assert!(top.contains('…'));
        assert!(!top.contains(title));
    }

    #[test]
    fn progress_bar_shapes() {
        assert_eq!(progress_bar(0.0, 0), "");
        assert_eq!(progress_bar(0.0, 4), "░░░░");
        assert_eq!(progress_bar(1.0, 4), "████");
        assert_eq!(progress_bar(0.5, 4), "██░░");
        assert_eq!(progress_bar(-1.0, 3), "░░░");
        assert_eq!(progress_bar(2.0, 3), "███");
        assert_eq!(progress_bar(0.5, 5).chars().count(), 5);
    }
}
