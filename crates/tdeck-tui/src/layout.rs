//! Responsive cockpit layout regions (wide / medium / narrow breakpoints).

use ratatui::layout::Rect;

/// Minimum columns that still pin the sidebar next to the workspace.
pub const SIDEBAR_MIN_WIDTH: u16 = 105;
/// Minimum columns for the wide cockpit (sidebar + workspace + inspector).
pub const WIDE_MIN_WIDTH: u16 = 120;

/// Full header rows: brand line, chip line, separator.
const HEADER_ROWS: u16 = 3;
/// Short terminals collapse the header to a single row.
const COMPACT_HEIGHT: u16 = 18;
/// Frames shorter than this cannot spare a row for the tab strip.
const MIN_TABS_HEIGHT: u16 = 5;
/// The tab bar is a single full-width row below the header.
const TAB_ROWS: u16 = 1;

/// Sidebar width in the wide layout.
const WIDE_SIDEBAR: u16 = 30;
/// Sidebar width in the medium layout.
const MEDIUM_SIDEBAR: u16 = 24;
/// Inspector width in the wide layout.
const WIDE_INSPECTOR: u16 = 34;
/// Gap between adjacent regions.
const GUTTER: u16 = 1;

/// Share of the stacked body given to an expanded bottom inspector.
const INSPECTOR_PERCENT: u32 = 38;
/// Expanded inspector rect rows: seven inner rows plus two borders.
const INSPECTOR_MIN_EXPANDED: u16 = 9;
/// Compact inspector rect rows: one inner row plus two borders.
const INSPECTOR_MIN_COMPACT: u16 = 3;
/// Workspace rows kept free above the bottom inspector on stacked layouts.
const WORKSPACE_MIN_STACKED: u16 = 3;
/// Minimum height of the narrow sidebar drawer.
const DRAWER_MIN: u16 = 3;

/// Width class of the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Breakpoint {
    /// `>= 120` columns: three columns plus gutters.
    Wide,
    /// `105..=119` columns: sidebar + workspace, inspector at the bottom.
    Medium,
    /// `< 105` columns: workspace only, sidebar is an overlay drawer.
    Narrow,
}

/// Regions of the cockpit for one frame. Hidden regions are zero-sized.
#[derive(Clone, Copy, Debug)]
pub struct CockpitLayout {
    pub breakpoint: Breakpoint,
    pub header: Rect,
    /// Full-width tab bar directly below the header. Zero-height only when the
    /// frame is too short to spare a row.
    pub tabs: Rect,
    /// Zero-width when the sidebar is hidden.
    pub sidebar: Rect,
    pub workspace: Rect,
    /// Wide: right column. Medium/narrow: full-width bottom pane.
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
    } else if area.width >= SIDEBAR_MIN_WIDTH {
        Breakpoint::Medium
    } else {
        Breakpoint::Narrow
    }
}

/// Split a frame area into header, tab bar, sidebar, workspace, inspector and
/// status.
///
/// `sidebar_open` pins the sidebar in the wide layout and opens the top drawer
/// in the narrow layout. `inspector_expanded` raises the bottom inspector floor
/// from three rows to seven rows.
///
/// Every returned [`Rect`] is clamped inside `area`; tiny or zero-sized areas
/// collapse regions to zero size instead of panicking.
pub fn cockpit(area: Rect, sidebar_open: bool, inspector_expanded: bool) -> CockpitLayout {
    let breakpoint = breakpoint(area);

    let header_height = header_height(area);
    let tabs_height = tabs_height(area);
    let status_height = status_height(breakpoint, area, header_height, tabs_height);
    let body_y = area
        .y
        .saturating_add(header_height)
        .saturating_add(tabs_height);
    let body = Rect::new(
        area.x,
        body_y,
        area.width,
        area.height
            .saturating_sub(header_height)
            .saturating_sub(tabs_height)
            .saturating_sub(status_height),
    );

    let header = Rect::new(area.x, area.y, area.width, header_height);
    let tabs = Rect::new(
        area.x,
        area.y.saturating_add(header_height),
        area.width,
        tabs_height,
    );
    let status = Rect::new(
        area.x,
        body_y.saturating_add(body.height),
        area.width,
        status_height,
    );

    let (sidebar, workspace, inspector) = match breakpoint {
        Breakpoint::Wide => wide_body(body, sidebar_open),
        Breakpoint::Medium => medium_body(body, sidebar_open, inspector_expanded),
        Breakpoint::Narrow => narrow_body(body, sidebar_open, inspector_expanded),
    };

    let header = clamp(header, area);
    let tabs = clamp(tabs, area);
    let sidebar = clamp(sidebar, area);
    let workspace = clamp(workspace, area);
    let inspector = clamp(inspector, area);
    let status = clamp(status, area);

    CockpitLayout {
        breakpoint,
        header,
        tabs,
        sidebar,
        workspace,
        inspector,
        status,
        show_sidebar: sidebar_open && !sidebar.is_empty(),
        show_inspector: inspector.height > 0,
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

/// Tab rows for the frame: one normally, zero when the frame is very short.
fn tabs_height(area: Rect) -> u16 {
    if area.height < MIN_TABS_HEIGHT {
        0
    } else {
        TAB_ROWS.min(area.height)
    }
}

/// Status rows that still fit below the header and tab bar.
fn status_height(
    breakpoint: Breakpoint,
    area: Rect,
    header_height: u16,
    tabs_height: u16,
) -> u16 {
    let desired = match breakpoint {
        Breakpoint::Narrow => 2,
        Breakpoint::Wide | Breakpoint::Medium => 1,
    };
    desired.min(
        area.height
            .saturating_sub(header_height)
            .saturating_sub(tabs_height),
    )
}

/// Wide: `sidebar | gutter | workspace | gutter | inspector` (inspector full height).
fn wide_body(body: Rect, sidebar_open: bool) -> (Rect, Rect, Rect) {
    let inspector_width = WIDE_INSPECTOR.min(body.width);
    let inspector_x = body
        .x
        .saturating_add(body.width.saturating_sub(inspector_width));
    let inspector = Rect::new(inspector_x, body.y, inspector_width, body.height);

    let mut remaining = body.width.saturating_sub(inspector_width);
    let sidebar_width = if sidebar_open {
        WIDE_SIDEBAR.min(remaining)
    } else {
        0
    };
    remaining = remaining.saturating_sub(sidebar_width);
    let sidebar = if sidebar_open {
        Rect::new(body.x, body.y, sidebar_width, body.height)
    } else {
        empty_at(body)
    };

    let gutter_left = if sidebar_width > 0 && remaining > 0 {
        GUTTER.min(remaining)
    } else {
        0
    };
    remaining = remaining.saturating_sub(gutter_left);
    let gutter_right = if inspector_width > 0 && remaining > 0 {
        GUTTER.min(remaining)
    } else {
        0
    };
    remaining = remaining.saturating_sub(gutter_right);

    let workspace_x = body
        .x
        .saturating_add(sidebar_width)
        .saturating_add(gutter_left);
    let workspace = Rect::new(workspace_x, body.y, remaining, body.height);
    (sidebar, workspace, inspector)
}

/// Medium: `sidebar | gutter | rest`, then `rest` stacks workspace over inspector.
fn medium_body(body: Rect, sidebar_open: bool, inspector_expanded: bool) -> (Rect, Rect, Rect) {
    let (sidebar, rest) = if sidebar_open && body.width > 0 {
        let sidebar_width = MEDIUM_SIDEBAR.min(body.width);
        let gutter = if body.width > sidebar_width {
            GUTTER.min(body.width - sidebar_width)
        } else {
            0
        };
        let rest_width = body
            .width
            .saturating_sub(sidebar_width)
            .saturating_sub(gutter);
        (
            Rect::new(body.x, body.y, sidebar_width, body.height),
            Rect::new(
                body
                    .x
                    .saturating_add(sidebar_width)
                    .saturating_add(gutter),
                body.y,
                rest_width,
                body.height,
            ),
        )
    } else {
        (empty_at(body), body)
    };

    let (workspace, inspector) = stack_inspector(rest, inspector_expanded, WORKSPACE_MIN_STACKED);
    (sidebar, workspace, inspector)
}

/// Narrow: optional top drawer, then `workspace | gutter | inspector` below it.
fn narrow_body(body: Rect, sidebar_open: bool, inspector_expanded: bool) -> (Rect, Rect, Rect) {
    let (sidebar, rest) = if sidebar_open && body.height > 0 {
        let drawer = drawer_height(body.height);
        if drawer == 0 {
            (empty_at(body), body)
        } else {
            (
                Rect::new(body.x, body.y, body.width, drawer),
                Rect::new(
                    body.x,
                    body.y.saturating_add(drawer),
                    body.width,
                    body.height.saturating_sub(drawer),
                ),
            )
        }
    } else {
        (empty_at(body), body)
    };

    let (workspace, inspector) = stack_inspector(rest, inspector_expanded, WORKSPACE_MIN_STACKED);
    (sidebar, workspace, inspector)
}

/// Stack a full-width inspector under `rest`.
///
/// Expanded inspectors take 38% of the stacked area with at least nine rect
/// rows (seven inner rows plus borders). Compact inspectors are a fixed three
/// rect rows and are clamped so the workspace keeps at least `min_workspace`
/// rows. A one-row gutter always separates workspace from inspector.
fn stack_inspector(rest: Rect, expanded: bool, min_workspace: u16) -> (Rect, Rect) {
    if rest.width == 0 || rest.height == 0 {
        return (
            Rect::new(rest.x, rest.y, rest.width, rest.height),
            empty_at(rest),
        );
    }

    let inspector_height = if expanded {
        let share = (u32::from(rest.height) * INSPECTOR_PERCENT / 100) as u16;
        share
            .max(INSPECTOR_MIN_EXPANDED)
            .min(rest.height.saturating_sub(GUTTER))
    } else {
        INSPECTOR_MIN_COMPACT
            .min(rest.height.saturating_sub(min_workspace).saturating_sub(GUTTER))
    };
    if inspector_height == 0 {
        return (
            Rect::new(rest.x, rest.y, rest.width, rest.height),
            empty_at(rest),
        );
    }

    let workspace_height = rest
        .height
        .saturating_sub(inspector_height)
        .saturating_sub(GUTTER);
    let workspace = Rect::new(rest.x, rest.y, rest.width, workspace_height);
    let inspector = Rect::new(
        rest.x,
        rest
            .y
            .saturating_add(workspace_height)
            .saturating_add(GUTTER),
        rest.width,
        inspector_height,
    );
    (workspace, inspector)
}

/// Drawer height: 40% of the body, at least three rows, never starving the rest.
fn drawer_height(body_height: u16) -> u16 {
    let forty_percent = (u32::from(body_height) * 2 / 5) as u16;
    let cap = body_height.saturating_sub(WORKSPACE_MIN_STACKED);
    forty_percent.max(DRAWER_MIN).min(cap)
}

/// A zero-sized rect anchored at the given rect's origin.
fn empty_at(rect: Rect) -> Rect {
    Rect::new(rect.x, rect.y, 0, 0)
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
    const SIZES: [(u16, u16); 19] = [
        (0, 0),
        (1, 1),
        (2, 2),
        (4, 4),
        (5, 5),
        (20, 6),
        (40, 8),
        (55, 24),
        (60, 10),
        (60, 32),
        (78, 36),
        (104, 24),
        (105, 24),
        (110, 28),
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

    fn regions(layout: &CockpitLayout) -> [(&'static str, Rect); 6] {
        [
            ("header", layout.header),
            ("tabs", layout.tabs),
            ("sidebar", layout.sidebar),
            ("workspace", layout.workspace),
            ("inspector", layout.inspector),
            ("status", layout.status),
        ]
    }

    #[test]
    fn breakpoint_boundaries() {
        assert_eq!(breakpoint(area(104, 24)), Breakpoint::Narrow);
        assert_eq!(breakpoint(area(105, 24)), Breakpoint::Medium);
        assert_eq!(breakpoint(area(119, 24)), Breakpoint::Medium);
        assert_eq!(breakpoint(area(120, 24)), Breakpoint::Wide);
    }

    #[test]
    fn breakpoint_ignores_height() {
        assert_eq!(breakpoint(area(130, 0)), Breakpoint::Wide);
        assert_eq!(breakpoint(area(110, 0)), Breakpoint::Medium);
        assert_eq!(breakpoint(area(0, 40)), Breakpoint::Narrow);
    }

    #[test]
    fn wide_regions() {
        let frame = area(130, 36);
        let layout = cockpit(frame, true, true);
        assert_eq!(layout.breakpoint, Breakpoint::Wide);
        assert!(layout.show_sidebar);
        assert!(layout.show_inspector);

        assert_eq!(layout.header, Rect::new(0, 0, 130, 3));
        assert_eq!(layout.tabs, Rect::new(0, 3, 130, 1));
        assert_eq!(layout.status, Rect::new(0, 35, 130, 1));
        assert_eq!(layout.sidebar.width, 30);
        assert_eq!(layout.sidebar.height, 31);
        assert_eq!(layout.inspector.width, 34);
        assert_eq!(layout.inspector.height, 31);
        // Two gutters separate the three columns.
        assert_eq!(
            layout.workspace.x,
            layout.sidebar.x + layout.sidebar.width + 1
        );
        assert_eq!(
            layout.inspector.x,
            layout.workspace.x + layout.workspace.width + 1
        );
        assert_eq!(layout.workspace.height, 31);
        assert_eq!(layout.workspace.width, 64);
        assert_eq!(layout.tabs.y + layout.tabs.height, layout.workspace.y);
    }

    #[test]
    fn wide_without_sidebar_keeps_inspector() {
        let layout = cockpit(area(130, 36), false, false);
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
        let frame = area(110, 28);
        let layout = cockpit(frame, true, true);
        assert_eq!(layout.breakpoint, Breakpoint::Medium);
        assert!(layout.show_sidebar);
        assert!(layout.show_inspector);
        assert_eq!(layout.sidebar.width, 24);
        assert_eq!(
            layout.workspace.x,
            layout.sidebar.x + layout.sidebar.width + 1
        );
        assert_eq!(layout.workspace.width, 85);
        // Body is 23 rows: workspace 13, gutter 1, inspector 9 (38%).
        assert_eq!(layout.workspace.height, 13);
        assert_eq!(layout.inspector.width, 85);
        assert_eq!(layout.inspector.height, 9);
        assert_eq!(layout.inspector.x, layout.workspace.x);
        assert_eq!(
            layout.inspector.y,
            layout.workspace.y + layout.workspace.height + 1
        );
        assert_eq!(
            layout.inspector.y + layout.inspector.height,
            layout.status.y
        );
        assert_eq!(layout.status.height, 1);
        assert_eq!(layout.status.y + layout.status.height, frame.height);
        assert_eq!(layout.tabs.y + layout.tabs.height, layout.workspace.y);
    }

    #[test]
    fn medium_without_sidebar_uses_full_width() {
        let layout = cockpit(area(110, 28), false, true);
        assert!(!layout.show_sidebar);
        assert_eq!(layout.sidebar.width, 0);
        assert_eq!(layout.workspace.x, 0);
        assert_eq!(layout.workspace.width, 110);
        assert_eq!(layout.workspace.height, 13);
        assert_eq!(layout.inspector, Rect::new(0, 18, 110, 9));
    }

    #[test]
    fn narrow_without_drawer_shows_bottom_inspector() {
        let frame = area(55, 24);
        let layout = cockpit(frame, false, true);
        assert_eq!(layout.breakpoint, Breakpoint::Narrow);
        assert!(!layout.show_sidebar);
        assert!(layout.show_inspector);
        assert_eq!(layout.sidebar.width, 0);
        // Header 3, tabs 1, status 2, body 18: workspace 8, gutter 1, inspector 9.
        assert_eq!(layout.workspace, Rect::new(0, 4, 55, 8));
        assert_eq!(layout.inspector, Rect::new(0, 13, 55, 9));
        assert_eq!(layout.status, Rect::new(0, 22, 55, 2));
    }

    #[test]
    fn narrow_drawer_opens_on_top() {
        let frame = area(55, 24);
        let layout = cockpit(frame, true, true);
        assert_eq!(layout.breakpoint, Breakpoint::Narrow);
        assert!(layout.show_sidebar);
        assert!(layout.show_inspector);
        // Body 18 rows; drawer gets 40% (7), rest keeps the bottom inspector.
        assert_eq!(layout.sidebar, Rect::new(0, 4, 55, 7));
        assert_eq!(layout.workspace, Rect::new(0, 11, 55, 1));
        assert_eq!(layout.inspector, Rect::new(0, 13, 55, 9));
        assert_eq!(layout.sidebar.y + layout.sidebar.height, layout.workspace.y);
        assert!(!overlaps(layout.sidebar, layout.workspace));
        assert_eq!(layout.status.y + layout.status.height, frame.height);
    }

    #[test]
    fn inspector_is_a_bottom_pane_below_wide() {
        for width in [104u16, 105, 119] {
            let frame = area(width, 30);
            let layout = cockpit(frame, false, true);
            assert_ne!(layout.breakpoint, Breakpoint::Wide, "width {width}");
            assert!(layout.show_inspector, "width {width}");
            assert_eq!(layout.inspector.width, frame.width, "width {width}");
            assert_eq!(layout.inspector.x, frame.x, "width {width}");
            assert!(layout.inspector.y > layout.workspace.y, "width {width}");
            assert_eq!(
                layout.inspector.y + layout.inspector.height,
                layout.status.y,
                "width {width}"
            );
        }

        let wide = cockpit(area(120, 30), false, true);
        assert_eq!(wide.breakpoint, Breakpoint::Wide);
        assert_eq!(wide.inspector.y, wide.workspace.y);
        assert_eq!(wide.inspector.height, wide.workspace.height);
        assert!(wide.inspector.x > wide.workspace.x);
    }

    #[test]
    fn portrait_inspector_gets_at_least_seven_rows() {
        for (width, height) in [(78u16, 36u16), (60, 32)] {
            let frame = area(width, height);
            let layout = cockpit(frame, false, true);
            assert_eq!(layout.breakpoint, Breakpoint::Narrow);
            assert!(layout.show_inspector, "{width}x{height}");
            assert!(
                layout.inspector.height >= INSPECTOR_MIN_EXPANDED,
                "{width}x{height}: inspector {:?}",
                layout.inspector
            );
            assert!(layout.inspector.height >= 9);
            assert!(layout.workspace.height >= WORKSPACE_MIN_STACKED);
            assert_eq!(layout.inspector.width, layout.workspace.width);
            assert_eq!(
                layout.inspector.y + layout.inspector.height,
                layout.status.y
            );
        }
    }

    #[test]
    fn compact_inspector_gets_three_rows() {
        for (width, height) in [(78u16, 36u16), (60, 32)] {
            let frame = area(width, height);
            let expanded = cockpit(frame, false, true);
            let compact = cockpit(frame, false, false);
            assert!(compact.show_inspector, "{width}x{height}");
            assert_eq!(
                compact.inspector.height, INSPECTOR_MIN_COMPACT,
                "{width}x{height}: inspector {:?}",
                compact.inspector
            );
            assert_eq!(compact.inspector.height, 3);
            assert!(
                compact.workspace.height > expanded.workspace.height,
                "{width}x{height}: compact workspace {:?} did not grow from {:?}",
                compact.workspace,
                expanded.workspace
            );
            assert_eq!(
                compact.inspector.y + compact.inspector.height,
                compact.status.y
            );
        }
    }

    #[test]
    fn inspector_toggle_changes_workspace_height() {
        let frame = area(78, 36);
        let expanded = cockpit(frame, false, true);
        let collapsed = cockpit(frame, false, false);

        // Body 30 rows: expanded inspector 38% (11), compact fixed 3.
        assert_eq!(expanded.inspector.height, 11);
        assert_eq!(collapsed.inspector.height, 3);
        assert_eq!(expanded.workspace.height, 18);
        assert_eq!(collapsed.workspace.height, 26);
        assert!(
            collapsed.workspace.height > expanded.workspace.height,
            "collapsed {:?} must be taller than expanded {:?}",
            collapsed.workspace,
            expanded.workspace
        );
    }

    #[test]
    fn header_collapses_on_short_terminals() {
        assert_eq!(cockpit(area(130, 18), true, false).header.height, 1);
        assert_eq!(cockpit(area(130, 17), true, false).header.height, 1);
        assert_eq!(cockpit(area(130, 19), true, false).header.height, 3);
        assert_eq!(cockpit(area(55, 6), true, false).header.height, 1);
    }

    #[test]
    fn tabs_span_the_full_width() {
        for (width, height) in SIZES {
            let frame = area(width, height);
            let layout = cockpit(frame, true, true);
            assert_eq!(layout.tabs.x, frame.x, "at {width}x{height}");
            assert_eq!(layout.tabs.width, frame.width, "at {width}x{height}");
            assert_eq!(
                layout.tabs.y,
                layout.header.y + layout.header.height,
                "at {width}x{height}"
            );
            if height < MIN_TABS_HEIGHT {
                assert_eq!(layout.tabs.height, 0, "at {width}x{height}");
            } else {
                assert_eq!(layout.tabs.height, 1, "at {width}x{height}");
                // Wide bodies start immediately below the tab bar.
                if layout.breakpoint == Breakpoint::Wide && layout.workspace.height > 0 {
                    assert_eq!(
                        layout.tabs.y + layout.tabs.height,
                        layout.workspace.y,
                        "at {width}x{height}"
                    );
                    assert_eq!(
                        layout.tabs.y + layout.tabs.height,
                        layout.inspector.y,
                        "at {width}x{height}"
                    );
                }
            }
        }
    }

    #[test]
    fn tiny_areas_do_not_panic() {
        for (width, height) in SIZES {
            for sidebar_open in [false, true] {
                for inspector_expanded in [false, true] {
                    let frame = area(width, height);
                    let layout = cockpit(frame, sidebar_open, inspector_expanded);
                    for (name, rect) in regions(&layout) {
                        assert!(
                            inside(rect, frame),
                            "{name} {rect:?} escapes {frame:?} \
                             ({sidebar_open}, {inspector_expanded})"
                        );
                    }
                }
            }
        }
        // Explicit worst cases from the contract.
        for (width, height) in [(0, 0), (20, 6), (55, 24), (110, 28), (130, 36)] {
            let _ = cockpit(area(width, height), true, true);
            let _ = cockpit(area(width, height), false, false);
        }
    }

    #[test]
    fn regions_never_overlap() {
        for (width, height) in SIZES {
            for sidebar_open in [false, true] {
                for inspector_expanded in [false, true] {
                    let layout = cockpit(area(width, height), sidebar_open, inspector_expanded);
                    let all = regions(&layout);
                    for (i, (name_a, a)) in all.iter().enumerate() {
                        for (name_b, b) in all.iter().skip(i + 1) {
                            assert!(
                                !overlaps(*a, *b),
                                "{name_a} {a:?} overlaps {name_b} {b:?} \
                                 at {width}x{height} (sidebar_open={sidebar_open}, \
                                 inspector_expanded={inspector_expanded})"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn status_sits_at_the_bottom() {
        for (width, height) in SIZES {
            let frame = area(width, height);
            let layout = cockpit(frame, true, true);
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
                for inspector_expanded in [false, true] {
                    let frame = area(width, height);
                    let layout = cockpit(frame, sidebar_open, inspector_expanded);
                    let body_top = layout.tabs.y.saturating_add(layout.tabs.height);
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
                            rect.y >= body_top
                                && rect.y.saturating_add(rect.height) <= body_bottom,
                            "{name} {rect:?} is outside the body rows {body_top}..{body_bottom} \
                             at {width}x{height} (sidebar_open={sidebar_open}, \
                             inspector_expanded={inspector_expanded})"
                        );
                    }
                }
            }
        }
    }
}
