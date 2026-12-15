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

/// Compact a `a · b · c` target to `a · b` for narrow status bars.
fn compact_target(target: &str) -> String {
    let parts: Vec<&str> = target.split(" · ").collect();
    if parts.len() > 2 {
        parts[..2].join(" · ")
    } else {
        target.to_string()
    }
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

/// Build `key` + ` action` hint segments, wrapping on whole hints only.
///
/// `max_lines` caps the number of hint lines; hints that do not fit on any line
/// are dropped whole instead of being cut mid-word.
fn hint_lines(
    hints: &[(&str, &str)],
    width: usize,
    theme: &Theme,
    max_lines: usize,
) -> Vec<Vec<Seg>> {
    let key_style = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let action_style = Style::default().fg(theme.dim);
    let mut lines = Vec::new();
    let mut segs: Vec<Seg> = Vec::new();
    let mut used = 0usize;

    for (key, action) in hints {
        if lines.len() >= max_lines {
            break;
        }
        let width_needed = hint_width(key, action);
        if width_needed > width {
            continue;
        }
        let separator = if segs.is_empty() { 0 } else { 2 };
        if !segs.is_empty() && used + separator + width_needed > width {
            lines.push(std::mem::take(&mut segs));
            used = 0;
            if lines.len() >= max_lines {
                break;
            }
        }
        if !segs.is_empty() {
            segs.push(Seg::new("  ", action_style));
            used += 2;
        }
        segs.push(Seg::new((*key).to_string(), key_style));
        used += key.chars().count();
        if !action.is_empty() {
            segs.push(Seg::new(format!(" {action}"), action_style));
            used += 1 + action.chars().count();
        }
    }

    if !segs.is_empty() && lines.len() < max_lines {
        lines.push(segs);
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

/// Inactive tab style for the strip.
fn tab_style(active: bool) -> Style {
    if active {
        Style::default()
            .fg(ACCENT)
            .add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        Style::default().fg(DIM)
    }
}

/// Width of a tab strip viewport, including separators and hidden-tab markers.
fn viewport_width(label_widths: &[usize], start: usize, end: usize) -> usize {
    let count = end.saturating_sub(start) + 1;
    let labels: usize = label_widths[start..=end].iter().sum();
    let markers = usize::from(start > 0) + usize::from(end + 1 < label_widths.len());
    labels + 2 * count + 4 * markers - 2
}

/// Build the labels for one density: `0` full, `1` medium, `2` compact.
fn label_set(tabs: &[(u8, &str, &str, &str)], density: usize) -> Vec<String> {
    tabs.iter()
        .map(|(number, full, medium, compact)| {
            let title = match density {
                0 => *full,
                1 => *medium,
                _ => *compact,
            };
            format!("[{number}] {title}")
        })
        .collect()
}

/// Total rendered width of a label row, including two-space separators.
fn strip_width(labels: &[String]) -> usize {
    labels.iter().map(|label| label.chars().count()).sum::<usize>()
        + 2 * labels.len().saturating_sub(1)
}

/// Density implied by the terminal width before fit checks: `0` full,
/// `1` medium, `2` compact.
fn density_for(width: usize) -> usize {
    if width >= 125 {
        0
    } else if width >= 82 {
        1
    } else {
        2
    }
}

/// Label set for the requested density, falling back to the next denser set
/// when the chosen one does not fit. Returns compact when nothing fits.
fn select_labels(tabs: &[(u8, &str, &str, &str)], width: usize) -> Vec<String> {
    for density in density_for(width)..=2 {
        let candidate = label_set(tabs, density);
        if strip_width(&candidate) <= width {
            return candidate;
        }
    }
    label_set(tabs, 2)
}

/// `[1] Launch & Games  [2] Containers …` strip.
///
/// Each tab carries `(number, full, medium, compact)` labels. The width picks
/// the target density (`>= 125` full, `82..=124` medium, `< 82` compact); when
/// that set does not fit, the next denser set is tried. When even the compact
/// set does not fit, a viewport scrolls around the active tab and marks hidden
/// neighbours with `‹` / `›`; the active label is never clipped.
pub fn tab_strip(tabs: &[(u8, &str, &str, &str)], active: usize, width: u16) -> Line<'static> {
    let width = width as usize;
    if width == 0 || tabs.is_empty() {
        return Line::default();
    }
    let active = active.min(tabs.len() - 1);
    let labels = select_labels(tabs, width);
    let label_widths: Vec<usize> = labels.iter().map(|label| label.chars().count()).collect();

    let full_width = strip_width(&labels);
    if full_width <= width {
        let mut segs = Vec::with_capacity(tabs.len() * 2);
        for (index, label) in labels.iter().enumerate() {
            if index > 0 {
                segs.push(Seg::new("  ", Style::default().fg(DIM)));
            }
            segs.push(Seg::new(label.clone(), tab_style(index == active)));
        }
        return build_line(&segs, width);
    }

    // A viewport always fits the active label; when even that is impossible we
    // return nothing rather than clipping it.
    if label_widths[active] > width {
        return Line::default();
    }

    let mut start = active;
    let mut end = active;
    loop {
        let mut expanded = false;
        if start > 0 && viewport_width(&label_widths, start - 1, end) <= width {
            start -= 1;
            expanded = true;
        }
        if end + 1 < label_widths.len() && viewport_width(&label_widths, start, end + 1) <= width {
            end += 1;
            expanded = true;
        }
        if !expanded {
            break;
        }
    }

    // Markers are only drawn when they still leave the active label intact.
    let show_markers = viewport_width(&label_widths, start, end) <= width;
    let mut segs = Vec::with_capacity(end - start + 3);
    if show_markers && start > 0 {
        segs.push(Seg::new("‹ ", Style::default().fg(DIM)));
    }
    for (index, label) in labels
        .iter()
        .enumerate()
        .skip(start)
        .take(end - start + 1)
    {
        if !segs.is_empty() {
            segs.push(Seg::new("  ", Style::default().fg(DIM)));
        }
        segs.push(Seg::new(label.clone(), tab_style(index == active)));
    }
    if show_markers && end + 1 < label_widths.len() {
        if !segs.is_empty() {
            segs.push(Seg::new("  ", Style::default().fg(DIM)));
        }
        segs.push(Seg::new(" ›", Style::default().fg(DIM)));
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

/// Bottom status bar: one wide line or up to three narrow lines (mode + target
/// and at most two hint lines), never wider than `width`.
///
/// Below 95 columns a `a · b · c` target is compacted to `a · b`. Hints are only
/// ever rendered as whole `key + action` segments; ones that do not fit are
/// dropped rather than cut mid-word.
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

    let target = if width < 95 {
        compact_target(target)
    } else {
        target.to_string()
    };
    let pill_text = format!(" {mode_label} ");
    let pill_len = pill_text.chars().count();
    let pill = Seg::new(pill_text, pill_style(mode_label, theme));

    if narrow || width < 80 {
        // Too narrow for anything but the mode pill.
        if width < 24 {
            return vec![build_line(&[pill], width)];
        }

        let mut first = vec![pill, Seg::new(" ", Style::default())];
        let target_room = width.saturating_sub(pill_len + 1);
        first.push(Seg::new(
            elide(&target, target_room),
            Style::default().fg(theme.text),
        ));
        let mut lines = vec![build_line(&first, width)];
        lines.extend(
            hint_lines(hints, width, theme, 2)
                .iter()
                .map(|segs| build_line(segs, width)),
        );
        if lines.len() < 2 {
            lines.push(Line::default());
        }
        return lines;
    }

    let mut segs = vec![pill, Seg::new(" ", Style::default())];
    let target_room = width.saturating_sub(pill_len + 1);
    let target = elide(&target, target_room);
    let used = pill_len + 1 + target.chars().count();
    segs.push(Seg::new(target, Style::default().fg(theme.text)));

    let room = width.saturating_sub(used + 1);
    if room > 0 {
        if let Some(hint_segs) = hint_lines(hints, room, theme, 1).pop() {
            let hint_width: usize = hint_segs.iter().map(|seg| seg.text.chars().count()).sum();
            let pad = width.saturating_sub(used + hint_width);
            if pad > 0 {
                segs.push(Seg::new(" ".repeat(pad), Style::default()));
            }
            segs.extend(hint_segs);
        }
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
        help_line("Panes", "Tab/BackTab cycle · 1-6 tabs", theme),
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

    const TABS: [(u8, &str, &str, &str); 6] = [
        (1, "Launch & Games", "Launch", "Run"),
        (2, "Containers", "Containers", "Box"),
        (3, "Drivers", "Drivers", "Drv"),
        (4, "Settings & Tweaks", "Tweaks", "Cfg"),
        (5, "Remote Hub", "Hub", "Hub"),
        (6, "Logs", "Logs", "Log"),
    ];

    /// Label the strip selects for `index` at `width`.
    fn label_at(width: u16, index: usize) -> String {
        select_labels(&TABS, width as usize)[index].clone()
    }

    const SIX_HINTS: [(&str, &str); 6] = [
        ("Tab", "pane"),
        ("1-6", "view"),
        ("↑↓/jk", "nav"),
        ("Enter", "launch"),
        ("z", "sidebar"),
        ("q", "quit"),
    ];

    const HINTS: [(&str, &str); 7] = [
        ("Tab", "pane"),
        ("1-6", "view"),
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
        let hints = [("Tab", "pane"), ("1-6", "view"), ("?", "help")];
        let lines = status_bar("NORMAL", "default · turnip", &hints, 80, true, &theme);
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|line| line.width() <= 80));
    }

    #[test]
    fn status_bar_compacts_target_and_keeps_hints_whole() {
        let theme = Theme::dark();
        for width in [45u16, 60, 78, 90, 120] {
            for narrow in [false, true] {
                let lines = status_bar(
                    "NORMAL",
                    "default · system · d3d11",
                    &SIX_HINTS,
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
                let text = lines
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n");
                if width < 95 {
                    assert!(
                        text.contains("default · system"),
                        "width {width} narrow {narrow}: {text}"
                    );
                    assert!(!text.contains("d3d11"), "width {width}: {text}");
                } else {
                    assert!(text.contains("d3d11"), "width {width}: {text}");
                }
                if width == 78 {
                    // Mode + target on the first line and at most two hint lines.
                    assert!(lines.len() <= 3, "78-wide status: {lines:?}");
                }
            }
        }
    }

    #[test]
    fn status_bar_keeps_mode_pill_at_24_columns() {
        let theme = Theme::dark();
        let lines = status_bar(
            "NORMAL",
            "default · system · d3d11",
            &SIX_HINTS,
            24,
            false,
            &theme,
        );
        assert!(!lines.is_empty());
        assert!(lines[0].to_string().contains("NORMAL"));
        assert!(lines.iter().all(|line| line.width() <= 24));
    }

    #[test]
    fn status_bar_never_cuts_a_hint() {
        let theme = Theme::dark();
        let hints = [("Enter", "launch"), ("↑↓/jk", "navigation")];
        let lines = status_bar("NORMAL", "target", &hints, 40, true, &theme);
        for line in &lines {
            let text = line.to_string();
            assert!(!text.contains('…'), "hint was elided: {text}");
            if text.contains("Enter") {
                assert!(text.contains("Enter launch"), "hint was cut: {text}");
            }
            if text.contains("↑↓/jk") {
                assert!(text.contains("↑↓/jk navigation"), "hint was cut: {text}");
            }
        }
    }

    #[test]
    fn tab_strip_fits_every_width_and_active_tab() {
        for width in [
            0u16, 1, 20, 30, 45, 60, 71, 81, 82, 90, 124, 125, 130, 200,
        ] {
            for active in 0..TABS.len() {
                let line = tab_strip(&TABS, active, width);
                assert!(
                    line.width() <= width as usize,
                    "width {width} active {active}: line width {}",
                    line.width()
                );
                if width == 0 {
                    assert!(line.to_string().is_empty());
                    continue;
                }
                let label = label_at(width, active);
                if label.chars().count() <= width as usize {
                    assert!(
                        line.to_string().contains(&label),
                        "width {width} active {active}: missing {label:?} in {line:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn tab_strip_shows_all_six_when_they_fit() {
        for width in [130u16, 82, 60] {
            let text = tab_strip(&TABS, 0, width).to_string();
            for number in 1..=6 {
                assert!(
                    text.contains(&format!("[{number}]")),
                    "width {width}: {text:?}"
                );
            }
        }
    }

    #[test]
    fn tab_strip_switches_density_at_the_contract_thresholds() {
        // Full labels from 125 columns up.
        let full = tab_strip(&TABS, 0, 130).to_string();
        assert!(full.contains("Launch & Games"), "130-wide: {full:?}");
        assert!(full.contains("Remote Hub"), "130-wide: {full:?}");
        assert!(full.contains("Settings & Tweaks"), "130-wide: {full:?}");

        // Medium labels at 82..=124 columns.
        for width in [90u16, 82] {
            let medium = tab_strip(&TABS, 0, width).to_string();
            assert!(
                medium.contains("[5] Hub") && medium.contains("[4] Tweaks"),
                "width {width}: {medium:?}"
            );
            assert!(
                !medium.contains("Remote Hub"),
                "width {width} should not use full labels: {medium:?}"
            );
        }

        // Compact labels below 82 columns.
        let compact = tab_strip(&TABS, 4, 60).to_string();
        assert!(compact.contains("[1] Run"), "60-wide: {compact:?}");
        assert!(compact.contains("[5] Hub"), "60-wide: {compact:?}");
        assert!(compact.contains("[6] Log"), "60-wide: {compact:?}");
    }

    #[test]
    fn tab_strip_scrolls_with_markers_below_compact() {
        for width in [45u16, 30] {
            let text = tab_strip(&TABS, 4, width).to_string();
            assert!(
                text.contains('‹') || text.contains('›'),
                "width {width} hides tabs without a marker: {text:?}"
            );
            assert!(text.contains("[5] Hub"), "width {width}: {text:?}");
        }

        // An edge tab scrolls toward the neighbours it can still show.
        let start = tab_strip(&TABS, 0, 30).to_string();
        assert!(start.contains("[1] Run"), "30-wide: {start:?}");
        assert!(start.contains('›'), "30-wide: {start:?}");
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
