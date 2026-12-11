//! Responsive cockpit layout regions (wide / medium / narrow breakpoints).

use ratatui::layout::{Constraint, Direction, Layout, Rect};

/// Minimum columns for the wide cockpit (sidebar + workspace + inspector).
const WIDE_MIN_WIDTH: u16 = 120;
/// Below this width the cockpit is narrow (sidebar becomes a drawer).
const MEDIUM_MIN_WIDTH: u16 = 85;

/// Full header rows: brand line, chip line, separator.
const HEADER_ROWS: u16 = 3;
/// Short terminals collapse the header to a single row.
const COMPACT_HEIGHT: u16 = 18;

/// Sidebar width in the wide layout.
const WIDE_SIDEBAR: u16 = 30;
/// Sidebar width in the medium layout.
const MEDIUM_SIDEBAR: u16 = 24;
/// Inspector width in the wide layout.
const WIDE_INSPECTOR: u16 = 34;
/// Gap between adjacent columns.
const GUTTER: u16 = 1;

/// Width class of the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Breakpoint {
    /// `>= 120` columns: three columns plus gutters.
    Wide,
    /// `85..=119` columns: sidebar + workspace.
    Medium,
    /// `< 85` columns: workspace only, sidebar is an overlay drawer.
    Narrow,
}

/// Regions of the cockpit for one frame. Hidden regions are zero-sized.
#[derive(Clone, Copy, Debug)]
pub struct CockpitLayout {
    pub breakpoint: Breakpoint,
    pub header: Rect,
    /// Zero-width when the sidebar is hidden.
    pub sidebar: Rect,
    pub workspace: Rect,
    /// Zero-sized unless the wide layout is active.
    pub inspector: Rect,
    /// One row on wide/medium, two rows on narrow.
    pub status: Rect,
    pub show_sidebar: bool,
    pub show_inspector: bool,
}

/// Classify a frame area by its column count.
pub fn breakpoint(area: Rect) -> Breakpoint {
    if area.width >= WIDE_MIN_WIDTH {
        Breakpoint::Wide
    } else if area.width >= MEDIUM_MIN_WIDTH {
        Breakpoint::Medium
    } else {
        Breakpoint::Narrow
    }
}

/// Split a frame area into header, sidebar, workspace, inspector and status.
///
/// Every returned [`Rect`] is clamped inside `area`; tiny or zero-sized areas
/// collapse regions to zero size instead of panicking.
pub fn cockpit(area: Rect, sidebar_open: bool) -> CockpitLayout {
    let breakpoint = breakpoint(area);

    let header_height = header_height(area);
    let status_height = status_height(breakpoint, area, header_height);
    let body = Rect::new(
        area.x,
        area.y.saturating_add(header_height),
        area.width,
        area.height
            .saturating_sub(header_height)
            .saturating_sub(status_height),
    );

    let header = Rect::new(area.x, area.y, area.width, header_height);
    let status = Rect::new(
        area.x,
        area.y
            .saturating_add(header_height)
            .saturating_add(body.height),
        area.width,
        status_height,
    );

    let (sidebar, workspace, inspector) = match breakpoint {
        Breakpoint::Wide => wide_body(body, sidebar_open),
        Breakpoint::Medium => medium_body(body, sidebar_open),
        Breakpoint::Narrow => narrow_body(body, sidebar_open),
    };

    let header = clamp(header, area);
    let sidebar = clamp(sidebar, area);
    let workspace = clamp(workspace, area);
    let inspector = clamp(inspector, area);
    let status = clamp(status, area);

    CockpitLayout {
        breakpoint,
        header,
        sidebar,
        workspace,
        inspector,
        status,
        show_sidebar: sidebar_open && !sidebar.is_empty() && !body.is_empty(),
        show_inspector: breakpoint == Breakpoint::Wide && !inspector.is_empty() && !body.is_empty(),
    }
}

/// Header rows for the frame: three normally, one on short terminals.
fn header_height(area: Rect) -> u16 {
    let desired = if area.height <= COMPACT_HEIGHT {
        1
    } else {
        HEADER_ROWS
    };
    desired.min(area.height)
}

/// Status rows that still fit below the header.
fn status_height(breakpoint: Breakpoint, area: Rect, header_height: u16) -> u16 {
    let desired = match breakpoint {
        Breakpoint::Narrow => 2,
        Breakpoint::Wide | Breakpoint::Medium => 1,
    };
    desired.min(area.height.saturating_sub(header_height))
}

/// Wide: `sidebar | gutter | workspace | gutter | inspector`.
fn wide_body(body: Rect, sidebar_open: bool) -> (Rect, Rect, Rect) {
    let inspector_width = WIDE_INSPECTOR.min(body.width);
    if sidebar_open && body.width > 0 {
        let sidebar_width = WIDE_SIDEBAR.min(body.width);
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(sidebar_width),
                Constraint::Length(GUTTER),
                Constraint::Min(0),
                Constraint::Length(GUTTER),
                Constraint::Length(inspector_width),
            ])
            .split(body);
        (chunks[0], chunks[2], chunks[4])
    } else {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(GUTTER),
                Constraint::Length(inspector_width),
            ])
            .split(body);
        (empty_at(body), chunks[0], chunks[2])
    }
}

/// Medium: `sidebar | gutter | workspace`; inspector is folded into the
/// workspace by the caller, so it stays zero-sized here.
fn medium_body(body: Rect, sidebar_open: bool) -> (Rect, Rect, Rect) {
    let inspector = empty_at(right_edge(body));
    if sidebar_open && body.width > 0 {
        let sidebar_width = MEDIUM_SIDEBAR.min(body.width);
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(sidebar_width),
                Constraint::Length(GUTTER),
                Constraint::Min(0),
            ])
            .split(body);
        (chunks[0], chunks[2], inspector)
    } else {
        (empty_at(body), body, inspector)
    }
}

/// Narrow: workspace only, or a sidebar drawer over the top 40% of the body.
fn narrow_body(body: Rect, sidebar_open: bool) -> (Rect, Rect, Rect) {
    let inspector = empty_at(right_edge(body));
    if sidebar_open && body.height > 0 {
        let drawer = drawer_height(body.height);
        let sidebar = Rect::new(body.x, body.y, body.width, drawer);
        let workspace = Rect::new(
            body.x,
            body.y.saturating_add(drawer),
            body.width,
            body.height.saturating_sub(drawer),
        );
        (sidebar, workspace, inspector)
    } else {
        (empty_at(body), body, inspector)
    }
}

/// Drawer height: 40% of the body, at least one row, never taller than body.
fn drawer_height(body_height: u16) -> u16 {
    let forty_percent = (u32::from(body_height) * 2 / 5) as u16;
    forty_percent.max(1).min(body_height)
}

/// A zero-sized rect anchored at the given rect's origin.
fn empty_at(rect: Rect) -> Rect {
    Rect::new(rect.x, rect.y, 0, 0)
}

/// The far right edge of a rect (empty anchor for hidden regions).
fn right_edge(rect: Rect) -> Rect {
    Rect::new(rect.x.saturating_add(rect.width), rect.y, 0, 0)
}

/// Intersect `rect` with `area`, saturating on every edge.
fn clamp(rect: Rect, area: Rect) -> Rect {
    let area_right = area.x.saturating_add(area.width);
    let area_bottom = area.y.saturating_add(area.height);
    let left = rect.x.max(area.x).min(area_right);
    let top = rect.y.max(area.y).min(area_bottom);
    let right = rect.x.saturating_add(rect.width).min(area_right);
    let bottom = rect.y.saturating_add(rect.height).min(area_bottom);
    Rect::new(
        left,
        top,
        right.saturating_sub(left),
        bottom.saturating_sub(top),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frame sizes exercised by the layout invariants.
    const SIZES: [(u16, u16); 14] = [
        (0, 0),
        (1, 1),
        (2, 2),
        (20, 6),
        (40, 8),
        (55, 24),
        (84, 24),
        (85, 24),
        (90, 28),
        (119, 30),
        (120, 24),
        (130, 36),
        (200, 50),
        (130, 1),
    ];

    fn area(width: u16, height: u16) -> Rect {
        Rect::new(0, 0, width, height)
    }

    fn inside(rect: Rect, frame: Rect) -> bool {
        rect.x >= frame.x
            && rect.y >= frame.y
            && rect.x.saturating_add(rect.width) <= frame.x.saturating_add(frame.width)
            && rect.y.saturating_add(rect.height) <= frame.y.saturating_add(frame.height)
    }

    fn overlaps(a: Rect, b: Rect) -> bool {
        a.x < b.x.saturating_add(b.width)
            && b.x < a.x.saturating_add(a.width)
            && a.y < b.y.saturating_add(b.height)
            && b.y < a.y.saturating_add(a.height)
    }

    fn regions(layout: &CockpitLayout) -> [(&'static str, Rect); 5] {
        [
            ("header", layout.header),
            ("sidebar", layout.sidebar),
            ("workspace", layout.workspace),
            ("inspector", layout.inspector),
            ("status", layout.status),
        ]
    }

    #[test]
    fn breakpoint_boundaries() {
        assert_eq!(breakpoint(area(84, 24)), Breakpoint::Narrow);
        assert_eq!(breakpoint(area(85, 24)), Breakpoint::Medium);
        assert_eq!(breakpoint(area(119, 24)), Breakpoint::Medium);
        assert_eq!(breakpoint(area(120, 24)), Breakpoint::Wide);
    }

    #[test]
    fn breakpoint_ignores_height() {
        assert_eq!(breakpoint(area(130, 0)), Breakpoint::Wide);
        assert_eq!(breakpoint(area(90, 0)), Breakpoint::Medium);
        assert_eq!(breakpoint(area(0, 40)), Breakpoint::Narrow);
    }

    #[test]
    fn wide_regions() {
        let frame = area(130, 36);
        let layout = cockpit(frame, true);
        assert_eq!(layout.breakpoint, Breakpoint::Wide);
        assert!(layout.show_sidebar);
        assert!(layout.show_inspector);

        assert_eq!(layout.header, Rect::new(0, 0, 130, 3));
        assert_eq!(layout.status, Rect::new(0, 35, 130, 1));
        assert_eq!(layout.sidebar.width, 30);
        assert_eq!(layout.sidebar.height, 32);
        assert_eq!(layout.inspector.width, 34);
        assert_eq!(layout.inspector.height, 32);
        // Two gutters separate the three columns.
        assert_eq!(
            layout.workspace.x,
            layout.sidebar.x + layout.sidebar.width + 1
        );
        assert_eq!(
            layout.inspector.x,
            layout.workspace.x + layout.workspace.width + 1
        );
        assert_eq!(layout.workspace.height, 32);
        assert_eq!(layout.workspace.width, 64);
    }

    #[test]
    fn wide_without_sidebar_keeps_inspector() {
        let layout = cockpit(area(130, 36), false);
        assert_eq!(layout.breakpoint, Breakpoint::Wide);
        assert!(!layout.show_sidebar);
        assert!(layout.show_inspector);
        assert_eq!(layout.sidebar.width, 0);
        assert_eq!(layout.inspector.width, 34);
        assert_eq!(layout.workspace.x, 0);
        assert_eq!(
            layout.inspector.x,
            layout.workspace.x + layout.workspace.width + 1
        );
    }

    #[test]
    fn medium_regions() {
        let frame = area(90, 28);
        let layout = cockpit(frame, true);
        assert_eq!(layout.breakpoint, Breakpoint::Medium);
        assert!(layout.show_sidebar);
        assert!(!layout.show_inspector);
        assert_eq!(layout.inspector.width, 0);
        assert_eq!(layout.inspector.height, 0);
        assert_eq!(layout.sidebar.width, 24);
        assert_eq!(
            layout.workspace.x,
            layout.sidebar.x + layout.sidebar.width + 1
        );
        assert_eq!(layout.workspace.width, 65);
        assert_eq!(layout.status.height, 1);
        assert_eq!(layout.status.y + layout.status.height, frame.height);
    }

    #[test]
    fn medium_without_sidebar_uses_full_width() {
        let layout = cockpit(area(90, 28), false);
        assert!(!layout.show_sidebar);
        assert_eq!(layout.sidebar.width, 0);
        assert_eq!(layout.workspace, Rect::new(0, 3, 90, 24));
        assert_eq!(layout.workspace.x, 0);
        assert_eq!(layout.workspace.width, 90);
    }

    #[test]
    fn narrow_hides_sidebar() {
        let frame = area(55, 24);
        let layout = cockpit(frame, false);
        assert_eq!(layout.breakpoint, Breakpoint::Narrow);
        assert!(!layout.show_sidebar);
        assert!(!layout.show_inspector);
        assert_eq!(layout.sidebar.width, 0);
        assert_eq!(layout.workspace, Rect::new(0, 3, 55, 19));
        assert_eq!(layout.status, Rect::new(0, 22, 55, 2));
    }

    #[test]
    fn narrow_drawer_opens_on_top() {
        let frame = area(55, 24);
        let layout = cockpit(frame, true);
        assert_eq!(layout.breakpoint, Breakpoint::Narrow);
        assert!(layout.show_sidebar);
        assert!(!layout.show_inspector);
        // Header 3 rows, status 2 rows, body 19 rows; drawer gets 40%.
        assert_eq!(layout.sidebar, Rect::new(0, 3, 55, 7));
        assert_eq!(layout.workspace, Rect::new(0, 10, 55, 12));
        assert_eq!(layout.sidebar.y + layout.sidebar.height, layout.workspace.y);
        assert!(!overlaps(layout.sidebar, layout.workspace));
        assert_eq!(layout.status.y + layout.status.height, frame.height);
    }

    #[test]
    fn header_collapses_on_short_terminals() {
        assert_eq!(cockpit(area(130, 18), true).header.height, 1);
        assert_eq!(cockpit(area(130, 17), true).header.height, 1);
        assert_eq!(cockpit(area(130, 19), true).header.height, 3);
        assert_eq!(cockpit(area(55, 6), true).header.height, 1);
    }

    #[test]
    fn tiny_areas_do_not_panic() {
        for (width, height) in SIZES {
            for sidebar_open in [false, true] {
                let frame = area(width, height);
                let layout = cockpit(frame, sidebar_open);
                for (name, rect) in regions(&layout) {
                    assert!(
                        inside(rect, frame),
                        "{name} {rect:?} escapes {frame:?} ({sidebar_open})"
                    );
                }
            }
        }
        // Explicit worst cases from the contract.
        for (width, height) in [(0, 0), (20, 6), (55, 24), (90, 28), (130, 36)] {
            let _ = cockpit(area(width, height), true);
            let _ = cockpit(area(width, height), false);
        }
    }

    #[test]
    fn regions_never_overlap() {
        for (width, height) in SIZES {
            for sidebar_open in [false, true] {
                let layout = cockpit(area(width, height), sidebar_open);
                let all = regions(&layout);
                for (i, (name_a, a)) in all.iter().enumerate() {
                    for (name_b, b) in all.iter().skip(i + 1) {
                        assert!(
                            !overlaps(*a, *b),
                            "{name_a} {a:?} overlaps {name_b} {b:?} \
                             at {width}x{height} (sidebar_open={sidebar_open})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn status_sits_at_the_bottom() {
        for (width, height) in SIZES {
            let frame = area(width, height);
            let layout = cockpit(frame, true);
            assert_eq!(
                layout.status.y.saturating_add(layout.status.height),
                frame.y.saturating_add(frame.height),
                "status must hug the bottom at {width}x{height}"
            );
            if layout.breakpoint == Breakpoint::Narrow {
                let expected = if height >= 3 {
                    2
                } else {
                    height.saturating_sub(1)
                };
                assert_eq!(layout.status.height, expected, "at {width}x{height}");
            } else {
                let expected = if height >= 2 { 1 } else { 0 };
                assert_eq!(layout.status.height, expected, "at {width}x{height}");
            }
        }
    }

    #[test]
    fn body_regions_fill_the_area() {
        for (width, height) in SIZES {
            for sidebar_open in [false, true] {
                let frame = area(width, height);
                let layout = cockpit(frame, sidebar_open);
                let body_top = layout.header.y.saturating_add(layout.header.height);
                let body_bottom = layout.status.y;
                for (name, rect) in [
                    ("sidebar", layout.sidebar),
                    ("workspace", layout.workspace),
                    ("inspector", layout.inspector),
                ] {
                    if rect.is_empty() {
                        continue;
                    }
                    assert!(
                        rect.y >= body_top && rect.y.saturating_add(rect.height) <= body_bottom,
                        "{name} {rect:?} is outside the body rows {body_top}..{body_bottom} \
                         at {width}x{height} (sidebar_open={sidebar_open})"
                    );
                }
            }
        }
    }
}
