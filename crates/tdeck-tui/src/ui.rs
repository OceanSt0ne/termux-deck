//! Cockpit rendering: panes, tab strip, inspector and overlays.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{
    hub_kind_label, shorten_home, App, Form, LogFilter, Mode, Pane, SettingKind, Tab,
    TweakFieldKind, TweaksEditor, VersionPicker,
};
use crate::layout::{self, Breakpoint};
use crate::theme::{Theme, BRAND};
use crate::widgets;
use tdeck_core::hub::{source_is_catalog, DownloadProgress, HubSource, ReleaseVersion};

/// Upper bound for ICD test output lines shown in the driver inspector.
const MAX_DRIVER_OUTPUT_LINES: usize = 10;

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let theme = Theme::dark();
    let cockpit = layout::cockpit(area, app.sidebar_open, app.inspector_expanded);

    frame.render_widget(Block::default().style(theme.base()), area);

    draw_header(frame, cockpit.header, app, &theme);
    if cockpit.tabs.height > 0 && cockpit.tabs.width > 0 {
        draw_tabs(frame, cockpit.tabs, app, &theme);
    }
    if cockpit.show_sidebar && cockpit.sidebar.width > 0 && cockpit.sidebar.height > 0 {
        draw_sidebar(frame, cockpit.sidebar, app, &theme);
    }
    draw_workspace(frame, cockpit.workspace, app, &theme);
    if cockpit.show_inspector && cockpit.inspector.width > 0 && cockpit.inspector.height > 0 {
        if cockpit.breakpoint == Breakpoint::Wide {
            draw_inspector(frame, cockpit.inspector, app, &theme);
        } else {
            draw_compact_inspector(frame, cockpit.inspector, app, &theme);
        }
    }
    draw_status(
        frame,
        cockpit.status,
        app,
        &theme,
        cockpit.breakpoint == Breakpoint::Narrow,
    );

    if let Some(picker) = &app.version_picker {
        draw_version_picker(frame, area, picker, &theme);
    }
    if let Some(form) = &app.modal {
        draw_modal(frame, area, form, &theme);
    }
    if let Some(editor) = &app.tweaks_editor {
        draw_tweaks_editor(frame, area, editor, &theme);
    }
    if let Some(name) = &app.pending_delete {
        widgets::confirm_dialog(
            frame,
            "Delete container",
            &format!("Remove container '{name}'? Every game is reassigned."),
            &theme,
        );
    } else if let Some(id) = &app.pending_game_delete {
        widgets::confirm_dialog(
            frame,
            "Delete game",
            &format!("Remove game profile '{id}' from disk?"),
            &theme,
        );
    }
    if app.help_open {
        widgets::help_overlay(frame, &theme);
    }
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let home = std::env::var("HOME").ok();
    let root = shorten_root(&app.paths.root().display().to_string(), home.as_deref());
    let mut lines = vec![Line::from(vec![
        Span::styled(format!(" {BRAND} "), theme.title(true)),
        Span::styled("cockpit", Style::default().fg(theme.dim)),
        Span::raw("  "),
        Span::styled(
            format!("v{}", tdeck_core::VERSION),
            Style::default().fg(theme.dim),
        ),
    ])];
    if area.height > 1 {
        lines.push(Line::from(vec![
            Span::styled(" session ", Style::default().fg(theme.dim)),
            Span::styled(
                app.session.mode.label().to_string(),
                Style::default().fg(theme.accent),
            ),
            Span::styled("  games ", Style::default().fg(theme.dim)),
            Span::raw(app.games.len().to_string()),
            Span::styled("  drivers ", Style::default().fg(theme.dim)),
            Span::raw(app.drivers.len().to_string()),
            Span::styled("  containers ", Style::default().fg(theme.dim)),
            Span::raw(format!("{}/{}", app.running_count(), app.containers.len())),
            Span::styled("  root ", Style::default().fg(theme.dim)),
            Span::raw(root),
        ]));
    }
    if area.height > 2 {
        lines.push(Line::from(Span::styled(
            "─".repeat(area.width as usize),
            Style::default().fg(theme.border),
        )));
    }
    frame.render_widget(Paragraph::new(lines).style(theme.base()), area);
}

fn draw_tabs(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let tabs: Vec<(u8, &str, &str, &str)> = Tab::ALL
        .iter()
        .map(|tab| {
            (
                tab.number(),
                tab.title(),
                tab.medium_title(),
                tab.compact_title(),
            )
        })
        .collect();
    let active = app.tab.number().saturating_sub(1) as usize;
    // The strip is sized by the full frame, not the workspace column.
    let strip = widgets::tab_strip(&tabs, active, area.width);
    frame.render_widget(Paragraph::new(strip).style(theme.base()), area);
}

fn draw_sidebar(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let block = widgets::pane("Navigation", app.focus == Pane::Sidebar, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let rows = Layout::vertical([Constraint::Length(6), Constraint::Min(0)]).split(inner);

    let mut nav = Vec::new();
    for tab in Tab::ALL {
        let count = match tab {
            Tab::Launch => app.games.len(),
            Tab::Containers => app.containers.len(),
            Tab::Drivers => app.drivers.len(),
            Tab::Settings => app.settings_rows.len(),
            Tab::Hub => app.hub_sources.len(),
            Tab::Logs => app.filtered_log().len(),
        };
        let running = match tab {
            Tab::Containers => Some(app.running_count() > 0),
            Tab::Launch => Some(app.launching),
            _ => None,
        };
        nav.push(widgets::tree_row(
            &format!("{} {}", tab.number(), tab.title()),
            Some(count),
            tab == app.tab,
            running,
            theme,
        ));
    }
    frame.render_widget(Paragraph::new(nav), rows[0]);

    draw_summary(frame, rows[1], app, theme);
}

fn draw_summary(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mut lines = vec![Line::from(Span::styled(
        "SUMMARY",
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ))];
    let driver = app.selected_driver_name().unwrap_or("no driver");
    let verdict = match &app.driver_test {
        Some(report) if report.name.as_str() == driver => {
            if report.ok {
                "ok"
            } else {
                "failed"
            }
        }
        Some(report) => {
            if report.ok {
                "ok"
            } else {
                "failed"
            }
        }
        None => "untested",
    };
    let verdict_style = if verdict == "ok" {
        Style::default().fg(theme.ok)
    } else if verdict == "failed" {
        Style::default().fg(theme.danger)
    } else {
        Style::default().fg(theme.dim)
    };
    lines.push(Line::from(vec![
        Span::styled("driver ", Style::default().fg(theme.dim)),
        Span::raw(driver.to_string()),
        Span::raw(" · "),
        Span::styled(verdict, verdict_style),
    ]));
    lines.push(Line::from(vec![
        Span::styled("containers ", Style::default().fg(theme.dim)),
        Span::raw(format!(
            "{}/{} running",
            app.running_count(),
            app.containers.len()
        )),
    ]));

    let width = area.width;
    let mem = app
        .telemetry
        .as_ref()
        .map(|telemetry| telemetry.memory_used_percent())
        .unwrap_or(0);
    lines.push(widgets::gauge_line(
        "RAM",
        f64::from(mem) / 100.0,
        &format!("{mem}%"),
        width,
    ));

    if let Some(progress) = &app.download_progress {
        let ratio = progress_ratio(progress);
        lines.push(widgets::gauge_line(
            "download",
            ratio,
            &progress.stage,
            width,
        ));
    }
    if app.task_busy() {
        let label = app.task_label.as_deref().unwrap_or("task");
        lines.push(widgets::gauge_line("task", 0.5, label, width));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .style(theme.pane())
            .wrap(Wrap { trim: true }),
        area,
    );
}

fn draw_workspace(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    match app.tab {
        Tab::Launch => draw_launch(frame, area, app, theme),
        Tab::Containers => draw_containers(frame, area, app, theme),
        Tab::Drivers => draw_drivers(frame, area, app, theme),
        Tab::Settings => draw_settings(frame, area, app, theme),
        Tab::Hub => draw_hub_tab(frame, area, app, theme),
        Tab::Logs => draw_logs(frame, area, app, theme),
    }
}

fn draw_launch(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.height == 0 {
        return;
    }
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(3),
    ])
    .split(area);

    let list_and_details =
        Layout::horizontal([Constraint::Percentage(46), Constraint::Percentage(54)]).split(rows[1]);

    frame.render_widget(
        Paragraph::new(search_line(
            "Search games",
            &app.game_search,
            matches!(app.search_focus, Some(crate::app::SearchField::Games)),
            theme,
        )),
        rows[0],
    );

    let games = app.filtered_games();
    let items: Vec<ListItem> = games
        .iter()
        .filter_map(|index| app.games.get(*index).map(|game| (index, game)))
        .map(|(_, game)| {
            let driver_ok = app.drivers.iter().any(|driver| driver.name == game.driver);
            ListItem::new(vec![
                Line::from(Span::styled(
                    game.title.clone(),
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                )),
                Line::from(vec![
                    Span::styled(
                        if driver_ok { "  " } else { "! " },
                        Style::default().fg(theme.warn),
                    ),
                    Span::styled(
                        format!("{} · {}", game.driver, game.container),
                        Style::default().fg(theme.dim),
                    ),
                ]),
            ])
        })
        .collect();
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(widgets::empty_state("No games match this search.", theme))
                .block(widgets::pane("Games", app.focus == Pane::Workspace, theme)),
            list_and_details[0],
        );
    } else {
        let list = List::new(items)
            .block(widgets::pane(
                &format!("Games ({})", games.len()),
                app.focus == Pane::Workspace,
                theme,
            ))
            .highlight_style(
                Style::default()
                    .bg(theme.accent)
                    .fg(theme.bg)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▸ ");
        let mut state = ListState::default().with_selected(Some(app.selected));
        frame.render_stateful_widget(list, list_and_details[0], &mut state);
    }

    draw_game_details(frame, list_and_details[1], app, theme);

    draw_quick_launch(frame, rows[2], app, theme);
}

fn draw_game_details(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let block = widgets::pane("Details", app.focus == Pane::Inspector, theme);
    let inner_width = block.inner(area).width as usize;
    let mut lines = Vec::new();
    if let Some(game) = app.selected_game() {
        lines.push(Line::from(Span::styled(
            truncate_end(&game.title, inner_width),
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(Span::styled(
            game.id.clone(),
            Style::default().fg(theme.dim),
        )));
        lines.push(field("Executable", &shorten_home(&game.executable), theme));
        if let Some(working_dir) = &game.working_dir {
            lines.push(field("Working dir", &shorten_home(working_dir), theme));
        }
        lines.push(field("Container", &game.container, theme));
        lines.push(field("Driver", &game.driver, theme));
        lines.push(field("Runner", &game.runner, theme));
        lines.push(field(
            "DXVK",
            game.dxvk.as_deref().unwrap_or("not managed"),
            theme,
        ));
        lines.push(field("Resolution", &game.resolution, theme));
        lines.push(field("Wine arch", game.arch.as_str(), theme));
        if let Some(description) = &game.description {
            lines.push(field("About", description, theme));
        }
        if !game.env.is_empty() {
            lines.push(Line::from(Span::styled(
                "Environment",
                Style::default().fg(theme.accent),
            )));
            for (key, value) in &game.env {
                lines.push(Line::from(vec![
                    Span::styled(format!("  {key}="), Style::default().fg(theme.dim)),
                    Span::styled(shorten_home(value), Style::default().fg(theme.ok)),
                ]));
            }
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Enter launch · e edit · t tweaks · d driver · c container · y runner · x dxvk",
            Style::default().fg(theme.dim),
        )));
    } else {
        lines.push(widgets::empty_state("Select a game profile.", theme));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(theme.pane())
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn draw_quick_launch(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let block = widgets::pane("Quick Test", false, theme);
    let mark = widgets::toggle_mark(app.benchmark_hud);
    let exe = if app.ad_hoc_exe.is_empty() {
        "(enter a path with r)".to_string()
    } else {
        shorten_home(&app.ad_hoc_exe)
    };
    let mut lines = vec![
        Line::from(vec![
            Span::styled("Run .exe ", Style::default().fg(theme.accent)),
            Span::raw(exe),
        ]),
        Line::from(vec![
            Span::styled(format!("{mark} "), Style::default().fg(theme.ok)),
            Span::styled(
                "Benchmark HUD (DXVK_HUD=fps,gpuload,devinfo)",
                Style::default().fg(theme.dim),
            ),
        ]),
    ];
    if let Some(status) = &app.ad_hoc_status {
        lines.push(Line::from(Span::styled(
            status.clone(),
            Style::default().fg(theme.warn),
        )));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(theme.pane())
            .wrap(Wrap { trim: true }),
        area,
    );
}

fn draw_containers(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.height == 0 {
        return;
    }
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
    frame.render_widget(
        Paragraph::new(search_line(
            "Search containers",
            &app.container_search,
            matches!(app.search_focus, Some(crate::app::SearchField::Containers)),
            theme,
        )),
        rows[0],
    );

    let columns =
        Layout::horizontal([Constraint::Percentage(46), Constraint::Percentage(54)]).split(rows[1]);

    let containers = app.filtered_containers();
    let items: Vec<ListItem> = containers
        .iter()
        .filter_map(|index| {
            app.containers
                .get(*index)
                .map(|container| (index, container))
        })
        .map(|(index, container)| {
            let status = app.container_status(*index);
            let (badge, badge_style) = if status.running {
                (
                    format!("[running {} proc]", status.processes),
                    Style::default().fg(theme.ok),
                )
            } else {
                ("[stopped]".to_string(), Style::default().fg(theme.dim))
            };
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(
                        container.name.clone(),
                        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("  "),
                    Span::styled(badge, badge_style),
                ]),
                Line::from(Span::styled(
                    format!(
                        "{} · {} games",
                        container.arch.as_str(),
                        container.game_count
                    ),
                    Style::default().fg(theme.dim),
                )),
                Line::from(Span::styled(
                    container_defaults_summary(container),
                    Style::default().fg(theme.dim),
                )),
            ])
        })
        .collect();
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(widgets::empty_state(
                "No containers match this search.",
                theme,
            ))
            .block(widgets::pane(
                "Containers",
                app.focus == Pane::Workspace,
                theme,
            )),
            columns[0],
        );
    } else {
        let list = List::new(items)
            .block(widgets::pane(
                &format!("Containers ({})", containers.len()),
                app.focus == Pane::Workspace,
                theme,
            ))
            .highlight_style(
                Style::default()
                    .bg(theme.accent)
                    .fg(theme.bg)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▸ ");
        let mut state = ListState::default().with_selected(Some(app.selected_container));
        frame.render_stateful_widget(list, columns[0], &mut state);
    }

    draw_container_details(frame, columns[1], app, theme);
}

fn draw_container_details(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let block = widgets::pane("Container Details", app.focus == Pane::Inspector, theme);
    let inner_width = block.inner(area).width as usize;
    let mut lines = Vec::new();
    if let Some(container) = app.selected_container_info() {
        let index = app
            .containers
            .iter()
            .position(|entry| entry.name == container.name)
            .unwrap_or(app.selected_container);
        let status = app.container_status(index);
        lines.push(Line::from(Span::styled(
            truncate_end(&container.name, inner_width),
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(Span::styled(
            truncate_start(
                &shorten_home(&container.path.display().to_string()),
                inner_width,
            ),
            Style::default().fg(theme.dim),
        )));
        lines.push(field(
            "Status",
            &if status.running {
                format!("running ({} processes)", status.processes)
            } else {
                "stopped".to_string()
            },
            theme,
        ));
        lines.push(field("Arch", container.arch.as_str(), theme));
        lines.push(field("Games", &container.game_count.to_string(), theme));
        lines.push(field(
            "Driver",
            container.default_driver.as_deref().unwrap_or("system"),
            theme,
        ));
        lines.push(field(
            "Runner",
            container.default_runner.as_deref().unwrap_or("default"),
            theme,
        ));
        lines.push(field(
            "DXVK",
            container.default_dxvk.as_deref().unwrap_or("not managed"),
            theme,
        ));
        lines.push(field(
            "Resolution",
            container
                .default_resolution
                .as_deref()
                .unwrap_or("1280x720"),
            theme,
        ));
        lines.push(field(
            "Windows",
            container
                .windows_version
                .as_deref()
                .unwrap_or("not recorded"),
            theme,
        ));
        lines.push(field(
            "Services",
            container.services_mode.as_deref().unwrap_or("default"),
            theme,
        ));
        lines.push(field(
            "Perf preset",
            container
                .default_perf_preset
                .map(|preset| preset.label())
                .unwrap_or("Balanced"),
            theme,
        ));
        if !container.drive_maps.is_empty() {
            lines.push(Line::from(Span::styled(
                "Drives",
                Style::default().fg(theme.accent),
            )));
            for map in &container.drive_maps {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {}: ", map.letter),
                        Style::default().fg(theme.dim),
                    ),
                    Span::raw(map.target.clone()),
                ]));
            }
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Enter desktop · f files · w winecfg · g regedit · c cmd · r .exe · d driver · y runner · x dxvk",
            Style::default().fg(theme.dim),
        )));
    } else {
        lines.push(widgets::empty_state("Select a container.", theme));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(theme.pane())
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn container_defaults_summary(container: &tdeck_core::ContainerInfo) -> String {
    let driver = container.default_driver.as_deref().unwrap_or("system");
    let runner = container.default_runner.as_deref().unwrap_or("default");
    let dxvk = container.default_dxvk.as_deref().unwrap_or("dxvk off");
    let resolution = container
        .default_resolution
        .as_deref()
        .unwrap_or("1280x720");
    format!("{driver} · {runner} · {dxvk} · {resolution}")
}

fn draw_drivers(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.height == 0 {
        return;
    }
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(1),
    ])
    .split(area);

    frame.render_widget(
        Paragraph::new(search_line(
            "Search drivers",
            &app.driver_search,
            matches!(app.search_focus, Some(crate::app::SearchField::Drivers)),
            theme,
        )),
        rows[0],
    );

    let columns =
        Layout::horizontal([Constraint::Percentage(44), Constraint::Percentage(56)]).split(rows[1]);

    let drivers = app.filtered_drivers();
    let items: Vec<ListItem> = drivers
        .iter()
        .filter_map(|index| app.drivers.get(*index).map(|driver| (index, driver)))
        .map(|(_, driver)| {
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(
                        driver.name.clone(),
                        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("  "),
                    Span::styled(
                        driver.kind.as_str().to_string(),
                        Style::default().fg(theme.accent),
                    ),
                ]),
                Line::from(Span::styled(
                    driver_location(driver),
                    Style::default().fg(theme.dim),
                )),
            ])
        })
        .collect();
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(widgets::empty_state("No drivers match this search.", theme)).block(
                widgets::pane("Drivers", app.focus == Pane::Workspace, theme),
            ),
            columns[0],
        );
    } else {
        let list = List::new(items)
            .block(widgets::pane(
                &format!("Drivers ({})", drivers.len()),
                app.focus == Pane::Workspace,
                theme,
            ))
            .highlight_style(
                Style::default()
                    .bg(theme.accent)
                    .fg(theme.bg)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▸ ");
        let mut state = ListState::default().with_selected(Some(app.selected_driver));
        frame.render_stateful_widget(list, columns[0], &mut state);
    }

    draw_driver_details(frame, columns[1], app, theme);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " v/Enter test ICD · i import · r refresh",
            Style::default().fg(theme.dim),
        ))),
        rows[2],
    );
}

fn draw_driver_details(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let block = widgets::pane("ICD Test", app.focus == Pane::Inspector, theme);
    let mut lines = Vec::new();
    if let Some(driver) = app.drivers.get(app.selected_driver) {
        lines.push(Line::from(Span::styled(
            driver.name.clone(),
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        )));
        lines.push(field("Kind", driver.kind.as_str(), theme));
        lines.push(field("API", &driver.api_version, theme));
        lines.push(field("Path", &driver_location(driver), theme));
    } else {
        lines.push(widgets::empty_state("Select a driver.", theme));
    }

    if let Some(report) = &app.driver_test {
        let (verdict, style) = if report.ok {
            (
                "OK",
                Style::default().fg(theme.ok).add_modifier(Modifier::BOLD),
            )
        } else {
            (
                "FAILED",
                Style::default()
                    .fg(theme.danger)
                    .add_modifier(Modifier::BOLD),
            )
        };
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled(format!("{} ", report.name), Style::default().fg(theme.dim)),
            Span::styled(verdict, style),
        ]));
        lines.push(field("ICD", ok_label(report.icd_ok), theme));
        lines.push(field("Library", ok_label(report.library_ok), theme));
        lines.push(field("Vulkaninfo", ok_label(report.vulkaninfo_ok), theme));
        if let Some(code) = report.exit_code {
            lines.push(field("Exit code", &code.to_string(), theme));
        }
        if !report.message.is_empty() {
            lines.push(field("Message", &report.message, theme));
        }
        if !report.output.is_empty() {
            for output in report.output.lines().take(MAX_DRIVER_OUTPUT_LINES) {
                lines.push(Line::from(Span::styled(
                    format!("  {output}"),
                    Style::default().fg(theme.dim),
                )));
            }
        }
    } else {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "v or Enter runs the Vulkan ICD test.",
            Style::default().fg(theme.dim),
        )));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(theme.pane())
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn draw_hub_tab(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.height == 0 {
        return;
    }
    let mut constraints = vec![
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(4),
    ];
    if app.download_progress.is_some() {
        constraints.push(Constraint::Length(1));
    }
    if app.version_picker.is_some() {
        constraints.push(Constraint::Length(4));
    }
    let rows = Layout::vertical(constraints).split(area);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " Remote Hub",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " · cached releases · r force-refresh",
                Style::default().fg(theme.dim),
            ),
        ])),
        rows[0],
    );
    frame.render_widget(Paragraph::new(hub_filter_line(app, theme)), rows[1]);

    draw_hub(frame, rows[2], app, theme);

    let mut row = 3;
    if let Some(progress) = &app.download_progress {
        let line = Line::from(vec![
            Span::styled(
                format!(" {} ", progress.stage),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(progress.item_name.clone(), Style::default().fg(theme.dim)),
        ]);
        frame.render_widget(Paragraph::new(line), rows[row]);
        row += 1;
    }
    if let Some(picker) = &app.version_picker {
        draw_version_summary(frame, rows[row], picker, theme);
    }
}

fn hub_filter_line(app: &App, theme: &Theme) -> Line<'static> {
    let focused = matches!(app.search_focus, Some(crate::app::SearchField::Hub));
    let mut search = if app.hub_search.is_empty() {
        "—".to_string()
    } else {
        app.hub_search.clone()
    };
    if focused {
        search.push('▌');
    }
    Line::from(vec![
        Span::styled(" Category: ", Style::default().fg(theme.accent)),
        Span::styled(
            app.hub_category_label().to_string(),
            Style::default()
                .fg(theme.text)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  Search: ", Style::default().fg(theme.accent)),
        Span::styled(
            search,
            Style::default().fg(if focused { theme.text } else { theme.dim }),
        ),
        Span::styled(
            "  [c category · / search]",
            Style::default().fg(theme.dim),
        ),
    ])
}

/// Four-row inline summary of the open release picker.
fn draw_version_summary(frame: &mut Frame, area: Rect, picker: &VersionPicker, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let block = widgets::pane("Versions", false, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut lines = Vec::new();
    if picker.loading {
        lines.push(Line::from(Span::styled(
            "Loading releases…",
            Style::default().fg(theme.accent),
        )));
    } else if let Some(error) = &picker.error {
        lines.push(Line::from(Span::styled(
            format!("error: {error}"),
            Style::default().fg(theme.danger),
        )));
    } else if let Some(version) = picker.versions.get(picker.selected) {
        lines.push(Line::from(vec![
            Span::styled("Versions: ", Style::default().fg(theme.dim)),
            Span::styled(
                version.tag.clone(),
                Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" · {} assets · Enter install", version.assets.len()),
                Style::default().fg(theme.dim),
            ),
        ]));
        if let Some(published) = version.published_at.as_deref() {
            lines.push(Line::from(Span::styled(
                format!("published {}", published_label(published)),
                Style::default().fg(theme.dim),
            )));
        }
    } else {
        lines.push(Line::from(Span::styled(
            "No releases found. Esc closes.",
            Style::default().fg(theme.dim),
        )));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .style(theme.pane())
            .wrap(Wrap { trim: true }),
        inner,
    );
}

fn draw_hub(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.height == 0 {
        return;
    }
    let is_catalog = app
        .selected_hub_source()
        .is_some_and(source_is_catalog);
    if !is_catalog {
        draw_hub_sources(frame, area, app, theme, true);
        return;
    }
    let source_height = (app.hub_sources.len() as u16 + 2)
        .clamp(4, (area.height / 2).max(4))
        .min(area.height);
    let rows = Layout::vertical([Constraint::Length(source_height), Constraint::Min(0)])
        .split(area);
    draw_hub_sources(frame, rows[0], app, theme, false);
    draw_hub_catalog(frame, rows[1], app, theme);
}

fn draw_hub_sources(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    theme: &Theme,
    show_footer: bool,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let block = widgets::pane(
        &format!("Hub sources ({})", app.hub_sources.len()),
        false,
        theme,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let list_area = if show_footer {
        let rows = Layout::vertical([Constraint::Min(2), Constraint::Length(1)]).split(inner);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Enter/v versions · i install · r refresh · c category · / search · H add source",
                Style::default().fg(theme.dim),
            ))),
            rows[1],
        );
        rows[0]
    } else {
        inner
    };
    let items: Vec<ListItem> = app
        .hub_sources
        .iter()
        .map(|source| {
            let location = source
                .repo
                .as_deref()
                .or(source.url.as_deref())
                .unwrap_or("no repo or URL");
            ListItem::new(Line::from(vec![
                Span::styled(
                    source.name.clone(),
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(
                    hub_kind_label(source.kind),
                    Style::default().fg(theme.magenta),
                ),
                Span::raw("  "),
                Span::styled(location.to_string(), Style::default().fg(theme.dim)),
            ]))
        })
        .collect();
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(widgets::empty_state(
                "No hub sources. Press H to add one.",
                theme,
            )),
            list_area,
        );
    } else {
        let list = List::new(items)
            .highlight_style(
                Style::default()
                    .bg(theme.accent)
                    .fg(theme.bg)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▸ ");
        let mut state = ListState::default().with_selected(Some(app.selected_hub));
        frame.render_stateful_widget(list, list_area, &mut state);
    }
}

fn draw_hub_catalog(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let filtered = app.filtered_hub_catalog();
    let total = app.hub_catalog.len();
    let block = widgets::pane(
        &format!("Catalog ({} of {})", filtered.len(), total),
        false,
        theme,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let rows = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).split(inner);
    if filtered.is_empty() {
        let message = if total == 0 {
            "Press r to load catalog"
        } else {
            "No catalog entries match this filter."
        };
        frame.render_widget(
            Paragraph::new(widgets::empty_state(message, theme)),
            rows[0],
        );
    } else {
        let window = rows[0].height.max(1) as usize;
        let items: Vec<ListItem> = filtered
            .iter()
            .take(window)
            .map(|entry| {
                let mut spans = vec![
                    Span::styled(
                        format!("[{}]", entry.content_type),
                        Style::default().fg(theme.accent),
                    ),
                    Span::raw(" "),
                    Span::styled(
                        entry.name.clone(),
                        Style::default()
                            .fg(theme.text)
                            .add_modifier(Modifier::BOLD),
                    ),
                ];
                if let Some(channel) = entry
                    .channel
                    .as_deref()
                    .filter(|channel| !channel.trim().is_empty())
                {
                    spans.push(Span::styled(
                        format!(" ({channel})"),
                        Style::default().fg(theme.dim),
                    ));
                }
                ListItem::new(Line::from(spans))
            })
            .collect();
        let list = List::new(items).highlight_style(
            Style::default()
                .bg(theme.accent)
                .fg(theme.bg)
                .add_modifier(Modifier::BOLD),
        );
        let mut state = ListState::default().with_selected(Some(0));
        frame.render_stateful_widget(list, rows[0], &mut state);
    }
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "Enter/v versions · i install · r reload · c category · / search",
            Style::default().fg(theme.dim),
        ))),
        rows[1],
    );
}

fn draw_settings(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let title = format!(
        "Settings · {}/{} · {}",
        app.settings_index + 1,
        app.settings_rows.len(),
        if app.settings_target_game() {
            "game profile"
        } else {
            "container defaults"
        }
    );
    let block = widgets::pane(&title, app.focus == Pane::Workspace, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let visible = inner.height as usize;
    let scroll = if app.settings_index < app.settings_scroll {
        app.settings_index
    } else if app.settings_index >= app.settings_scroll + visible {
        app.settings_index + 1 - visible
    } else {
        app.settings_scroll
    };
    let end = (scroll + visible).min(app.settings_rows.len());
    let mut lines: Vec<Line> = Vec::with_capacity(end.saturating_sub(scroll));
    let mut last_section = "";
    for (index, row) in app
        .settings_rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(end.saturating_sub(scroll))
    {
        if row.section != last_section {
            if !lines.is_empty() {
                lines.push(Line::from(""));
            }
            lines.push(Line::from(Span::styled(
                row.section.to_string(),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )));
            last_section = row.section;
        }
        let value = match row.kind {
            SettingKind::Toggle => widgets::toggle_mark(row.value == "on").to_string(),
            SettingKind::Choice => widgets::choice(&row.value),
            SettingKind::Number => format!("‹ {} ›", row.value),
            SettingKind::Text => row.value.clone(),
            SettingKind::Action => "[ run ]".to_string(),
        };
        lines.push(widgets::setting_row(
            &row.label,
            &value,
            setting_kind_label(row.kind),
            index == app.settings_index,
            inner.width,
        ));
    }
    if lines.is_empty() {
        lines.push(widgets::empty_state("No settings available.", theme));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .style(theme.pane())
            .wrap(Wrap { trim: false }),
        inner,
    );
}

fn setting_kind_label(kind: SettingKind) -> &'static str {
    match kind {
        SettingKind::Toggle => "toggle",
        SettingKind::Choice => "choice",
        SettingKind::Text => "text",
        SettingKind::Number => "number",
        SettingKind::Action => "action",
    }
}

fn draw_logs(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.height == 0 {
        return;
    }
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);

    let mut chips: Vec<Span> = vec![Span::styled("filter ", Style::default().fg(theme.dim))];
    for filter in LogFilter::ALL {
        let style = if filter == app.log_filter {
            Style::default()
                .bg(theme.accent)
                .fg(theme.bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.dim)
        };
        chips.push(Span::styled(format!(" {} ", filter.label()), style));
        chips.push(Span::raw(" "));
    }
    chips.push(Span::styled(
        format!(" · {} lines", app.filtered_log().len()),
        Style::default().fg(theme.dim),
    ));
    frame.render_widget(Paragraph::new(Line::from(chips)), rows[0]);

    let block = widgets::pane(
        if app.launching {
            "Launch log — running"
        } else {
            "Logs"
        },
        app.focus == Pane::Workspace,
        theme,
    );
    let inner = block.inner(rows[1]);
    frame.render_widget(block, rows[1]);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let filtered = app.filtered_log();
    let total = filtered.len();
    let height = inner.height as usize;
    let window = height.max(1);
    let max_scroll = total.saturating_sub(window);
    let scroll = app.log_scroll.min(max_scroll);
    let end = total.saturating_sub(scroll);
    let start = end.saturating_sub(window);
    let lines: Vec<Line> = filtered[start..end]
        .iter()
        .map(|line| Line::from(Span::styled((*line).to_string(), log_style(line, theme))))
        .collect();
    if lines.is_empty() {
        frame.render_widget(
            Paragraph::new(widgets::empty_state("No log lines yet.", theme)),
            inner,
        );
    } else {
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }
}

fn log_style(line: &str, theme: &Theme) -> Style {
    let lower = line.to_ascii_lowercase();
    if lower.contains("error")
        || lower.contains("failed")
        || lower.contains("failure")
        || lower.contains("panic")
        || lower.contains("could not")
    {
        Style::default().fg(theme.danger)
    } else if lower.contains("warn") || lower.contains("stderr") || lower.contains("missing") {
        Style::default().fg(theme.warn)
    } else if line.starts_with("──") {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text)
    }
}

fn draw_inspector(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    match app.tab {
        Tab::Launch => {
            if let Some(game) = app.selected_game() {
                let block = widgets::pane("Game Inspector", app.focus == Pane::Inspector, theme);
                let mut lines = vec![
                    Line::from(Span::styled(
                        game.title.clone(),
                        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                    )),
                    field("Executable", &shorten_home(&game.executable), theme),
                    field("Container", &game.container, theme),
                    field("Driver", &game.driver, theme),
                    field("Runner", &game.runner, theme),
                    field("Resolution", &game.resolution, theme),
                    field("DXVK", game.dxvk.as_deref().unwrap_or("not managed"), theme),
                    Line::from(""),
                    Line::from(Span::styled(
                        "Quick actions",
                        Style::default().fg(theme.accent),
                    )),
                    field("Enter", "launch", theme),
                    field("t", "tweaks editor", theme),
                    field("e", "edit profile", theme),
                    field("Del", "delete profile", theme),
                ];
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    format!("{} settings rows", app.settings_rows.len()),
                    Style::default().fg(theme.dim),
                )));
                frame.render_widget(
                    Paragraph::new(lines)
                        .block(block)
                        .style(theme.pane())
                        .wrap(Wrap { trim: true }),
                    area,
                );
            } else {
                inspector_empty(frame, area, "No game selected.", theme);
            }
        }
        Tab::Containers => {
            draw_container_details(frame, area, app, theme);
        }
        Tab::Drivers => {
            if let Some(driver) = app.drivers.get(app.selected_driver) {
                let block = widgets::pane("Driver", app.focus == Pane::Inspector, theme);
                let mut lines = vec![
                    Line::from(Span::styled(
                        driver.name.clone(),
                        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                    )),
                    field("Kind", driver.kind.as_str(), theme),
                    field("API", &driver.api_version, theme),
                    field("Path", &driver_location(driver), theme),
                ];
                if let Some(report) = &app.driver_test {
                    let (verdict, style) = if report.ok {
                        (
                            "OK",
                            Style::default().fg(theme.ok).add_modifier(Modifier::BOLD),
                        )
                    } else {
                        (
                            "FAILED",
                            Style::default()
                                .fg(theme.danger)
                                .add_modifier(Modifier::BOLD),
                        )
                    };
                    lines.push(Line::from(""));
                    lines.push(Line::from(vec![
                        Span::styled(format!("{} ", report.name), Style::default().fg(theme.dim)),
                        Span::styled(verdict, style),
                    ]));
                    if !report.message.is_empty() {
                        lines.push(field("Message", &report.message, theme));
                    }
                    for output in report.output.lines().take(MAX_DRIVER_OUTPUT_LINES) {
                        lines.push(Line::from(Span::styled(
                            format!("  {output}"),
                            Style::default().fg(theme.dim),
                        )));
                    }
                }
                frame.render_widget(
                    Paragraph::new(lines)
                        .block(block)
                        .style(theme.pane())
                        .wrap(Wrap { trim: true }),
                    area,
                );
            } else {
                inspector_empty(frame, area, "Select a driver.", theme);
            }
        }
        Tab::Hub => {
            if let Some(source) = app.selected_hub_source() {
                let block = widgets::pane("Hub Source", app.focus == Pane::Inspector, theme);
                let mut lines = vec![
                    Line::from(Span::styled(
                        source.name.clone(),
                        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                    )),
                    field("Kind", hub_kind_label(source.kind), theme),
                    field("Repo", source.repo.as_deref().unwrap_or("-"), theme),
                    field("URL", source.url.as_deref().unwrap_or("-"), theme),
                ];
                if let Some(description) = &source.description {
                    lines.push(field("About", description, theme));
                }
                if let Some(picker) = &app.version_picker {
                    lines.push(Line::from(""));
                    if picker.loading {
                        lines.push(Line::from(Span::styled(
                            "Loading releases…",
                            Style::default().fg(theme.accent),
                        )));
                    } else if let Some(error) = &picker.error {
                        lines.push(Line::from(Span::styled(
                            format!("error: {error}"),
                            Style::default().fg(theme.danger),
                        )));
                    } else if let Some(version) = picker.versions.get(picker.selected) {
                        lines.push(field("Release", &version.tag, theme));
                        if let Some(published) = version.published_at.as_deref() {
                            lines.push(field("Date", &published_label(published), theme));
                        }
                        if version.assets.is_empty() {
                            lines.push(Line::from(Span::styled(
                                "  (no suitable asset)",
                                Style::default().fg(theme.dim),
                            )));
                        }
                        for asset in version.assets.iter().take(4) {
                            lines.push(Line::from(vec![
                                Span::styled(
                                    format!("  {} ", asset.name),
                                    Style::default().fg(theme.dim),
                                ),
                                Span::styled(
                                    asset_size(asset.size),
                                    Style::default().fg(theme.text),
                                ),
                            ]));
                        }
                    } else {
                        lines.push(Line::from(Span::styled(
                            "No releases found.",
                            Style::default().fg(theme.dim),
                        )));
                    }
                }
                if let Some(progress) = &app.download_progress {
                    lines.push(Line::from(""));
                    lines.push(widgets::gauge_line(
                        &progress.stage,
                        progress_ratio(progress),
                        &progress.item_name,
                        area.width,
                    ));
                }
                frame.render_widget(
                    Paragraph::new(lines)
                        .block(block)
                        .style(theme.pane())
                        .wrap(Wrap { trim: true }),
                    area,
                );
            } else {
                inspector_empty(frame, area, "Select a hub source.", theme);
            }
        }
        Tab::Settings => {
            if let Some(row) = app.settings_rows.get(app.settings_index) {
                let block = widgets::pane("Setting Help", app.focus == Pane::Inspector, theme);
                let lines = vec![
                    Line::from(Span::styled(
                        row.label.clone(),
                        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        row.section.to_string(),
                        Style::default().fg(theme.accent),
                    )),
                    Line::from(""),
                    Line::from(Span::styled(
                        setting_kind_label(row.kind).to_string(),
                        Style::default().fg(theme.dim),
                    )),
                    Line::from(Span::styled(
                        row.help.clone(),
                        Style::default().fg(theme.text),
                    )),
                    Line::from(""),
                    Line::from(Span::styled(
                        "Enter/Space edit · ←/→ cycle · Del remove",
                        Style::default().fg(theme.dim),
                    )),
                ];
                frame.render_widget(
                    Paragraph::new(lines)
                        .block(block)
                        .style(theme.pane())
                        .wrap(Wrap { trim: true }),
                    area,
                );
            } else {
                inspector_empty(frame, area, "No setting selected.", theme);
            }
        }
        Tab::Logs => {
            let block = widgets::pane("Telemetry", app.focus == Pane::Inspector, theme);
            let mut lines = Vec::new();
            if let Some(telemetry) = &app.telemetry {
                lines.push(field(
                    "RAM",
                    &format!("{}%", telemetry.memory_used_percent()),
                    theme,
                ));
                lines.push(field(
                    "CPU",
                    &format!("{} MHz", telemetry.cpu_avg_mhz()),
                    theme,
                ));
                if let Some(gpu) = telemetry.gpu_freq_mhz {
                    lines.push(field("GPU", &format!("{gpu} MHz"), theme));
                }
                lines.push(field(
                    "Wine procs",
                    &telemetry.wine_processes.to_string(),
                    theme,
                ));
                lines.push(field(
                    "Box64 procs",
                    &telemetry.box64_processes.to_string(),
                    theme,
                ));
            } else {
                lines.push(widgets::empty_state("Telemetry not collected yet.", theme));
            }
            lines.push(Line::from(""));
            if !app.doctor_lines.is_empty() {
                lines.push(Line::from(Span::styled(
                    "Doctor",
                    Style::default().fg(theme.accent),
                )));
                for line in app.doctor_lines.iter().take(8) {
                    lines.push(Line::from(Span::styled(
                        truncate_end(line, area.width.saturating_sub(2) as usize),
                        Style::default().fg(theme.dim),
                    )));
                }
            } else {
                lines.push(Line::from(Span::styled(
                    "d runs the doctor.",
                    Style::default().fg(theme.dim),
                )));
            }
            frame.render_widget(
                Paragraph::new(lines)
                    .block(block)
                    .style(theme.pane())
                    .wrap(Wrap { trim: true }),
                area,
            );
        }
    }
}

fn draw_compact_inspector(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let focused = app.focus == Pane::Inspector;
    let block = widgets::pane("Inspector", focused, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let width = inner.width as usize;
    let room = inner.height as usize;
    let mut lines = compact_inspector_lines(app, width, focused, theme);
    if lines.len() > room {
        lines.truncate(room);
    } else if lines.len() < room {
        let hint = if app.inspector_expanded {
            "i compact · z nav · ? help"
        } else {
            "i expand · z nav · ? help"
        };
        // Blank padding goes after the context rows; the hint hugs the bottom.
        while lines.len() + 1 < room {
            lines.push(Line::from(""));
        }
        lines.push(Line::from(Span::styled(
            hint.to_string(),
            Style::default().fg(theme.dim),
        )));
    }
    frame.render_widget(Paragraph::new(lines).style(theme.pane()), inner);
}

/// One clipped, styled inspector row.
fn inspector_text(value: impl Into<String>, style: Style, width: usize) -> Line<'static> {
    let value = value.into();
    Line::from(Span::styled(truncate_end(&value, width), style))
}

/// Context rows for the bottom inspector.
///
/// The tab-specific headline comes first so a single-row (compact) pane still
/// shows something useful. Cockpit state is appended until there are at least
/// seven rows, which keeps an expanded pane free of blank padding.
fn compact_inspector_lines(
    app: &App,
    width: usize,
    focused: bool,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let dim = Style::default().fg(theme.dim);
    let text = Style::default().fg(theme.text).add_modifier(Modifier::BOLD);
    let accent = Style::default().fg(theme.accent);
    let mut lines = Vec::new();

    match app.tab {
        Tab::Launch => match app.selected_game() {
            Some(game) => {
                lines.push(inspector_text(game.title.clone(), text, width));
                lines.push(inspector_text(
                    format!("exe {}", shorten_home(&game.executable)),
                    dim,
                    width,
                ));
                if let Some(working_dir) = &game.working_dir {
                    lines.push(inspector_text(
                        format!("cwd {}", shorten_home(working_dir)),
                        dim,
                        width,
                    ));
                }
                lines.push(inspector_text(
                    format!("container {} · driver {}", game.container, game.driver),
                    dim,
                    width,
                ));
                lines.push(inspector_text(
                    format!("runner {} · {}", game.runner, game.resolution),
                    dim,
                    width,
                ));
                lines.push(inspector_text(
                    format!(
                        "dxvk {} · {}",
                        game.dxvk.as_deref().unwrap_or("not managed"),
                        game.arch.as_str()
                    ),
                    dim,
                    width,
                ));
                lines.push(inspector_text(
                    "Enter launch · t tweaks · e edit",
                    accent,
                    width,
                ));
            }
            None => {
                lines.push(inspector_text("No game selected.", text, width));
                lines.push(inspector_text(
                    "a adds a profile · / searches",
                    dim,
                    width,
                ));
                lines.push(inspector_text(
                    "Enter launches the highlighted game",
                    dim,
                    width,
                ));
            }
        },
        Tab::Containers => match app.selected_container_info() {
            Some(container) => {
                let index = app
                    .containers
                    .iter()
                    .position(|entry| entry.name == container.name)
                    .unwrap_or(app.selected_container);
                let status = app.container_status(index);
                let status_text = if status.running {
                    format!("running ({} proc)", status.processes)
                } else {
                    "stopped".to_string()
                };
                lines.push(inspector_text(container.name.clone(), text, width));
                lines.push(inspector_text(
                    format!("path {}", shorten_home(&container.path.display().to_string())),
                    dim,
                    width,
                ));
                lines.push(inspector_text(
                    format!("status {status_text} · arch {}", container.arch.as_str()),
                    dim,
                    width,
                ));
                lines.push(inspector_text(
                    format!(
                        "driver {} · runner {}",
                        container.default_driver.as_deref().unwrap_or("system"),
                        container.default_runner.as_deref().unwrap_or("default")
                    ),
                    dim,
                    width,
                ));
                lines.push(inspector_text(
                    format!(
                        "dxvk {} · {}",
                        container.default_dxvk.as_deref().unwrap_or("not managed"),
                        container
                            .default_resolution
                            .as_deref()
                            .unwrap_or("1280x720")
                    ),
                    dim,
                    width,
                ));
                lines.push(inspector_text(
                    format!(
                        "{} games · {} drive maps",
                        container.game_count,
                        container.drive_maps.len()
                    ),
                    dim,
                    width,
                ));
                lines.push(inspector_text(
                    "Enter desktop · f files · k kill",
                    accent,
                    width,
                ));
            }
            None => {
                lines.push(inspector_text("No container selected.", text, width));
                lines.push(inspector_text("n adds a container · / searches", dim, width));
            }
        },
        Tab::Drivers => {
            match app.drivers.get(app.selected_driver) {
                Some(driver) => {
                    lines.push(inspector_text(driver.name.clone(), text, width));
                    lines.push(inspector_text(
                        format!("kind {} · API {}", driver.kind.as_str(), driver.api_version),
                        dim,
                        width,
                    ));
                    lines.push(inspector_text(
                        format!("path {}", driver_location(driver)),
                        dim,
                        width,
                    ));
                }
                None => lines.push(inspector_text("No driver selected.", text, width)),
            }
            if let Some(report) = &app.driver_test {
                let (verdict, style) = if report.ok {
                    ("ok", Style::default().fg(theme.ok))
                } else {
                    ("failed", Style::default().fg(theme.danger))
                };
                lines.push(inspector_text(
                    format!("ICD {} {verdict}", report.name),
                    style,
                    width,
                ));
                if !report.message.is_empty() {
                    lines.push(inspector_text(report.message.clone(), dim, width));
                }
            }
            lines.push(inspector_text(
                "v/Enter test ICD · i import · r refresh",
                accent,
                width,
            ));
        }
        Tab::Hub => {
            if let Some(source) = app.selected_hub_source() {
                let location = source
                    .repo
                    .as_deref()
                    .or(source.url.as_deref())
                    .unwrap_or("no repo or URL");
                lines.push(inspector_text(source.name.clone(), text, width));
                lines.push(inspector_text(
                    format!("kind {} · {location}", hub_kind_label(source.kind)),
                    dim,
                    width,
                ));
                if let Some(description) = &source.description {
                    lines.push(inspector_text(description.clone(), dim, width));
                }
                if let Some(picker) = &app.version_picker {
                    if picker.loading {
                        lines.push(inspector_text("releases loading…", accent, width));
                    } else if let Some(error) = &picker.error {
                        lines.push(inspector_text(
                            format!("error: {error}"),
                            Style::default().fg(theme.danger),
                            width,
                        ));
                    } else if let Some(version) = picker.versions.get(picker.selected) {
                        let published = version
                            .published_at
                            .as_deref()
                            .map(published_label)
                            .unwrap_or_else(|| "-".to_string());
                        lines.push(inspector_text(
                            format!("release {} · {published}", version.tag),
                            accent,
                            width,
                        ));
                        for asset in version.assets.iter().take(3) {
                            lines.push(inspector_text(
                                format!("  {} · {}", asset.name, asset_size(asset.size)),
                                dim,
                                width,
                            ));
                        }
                    } else {
                        lines.push(inspector_text("No releases found.", dim, width));
                    }
                }
                if let Some(progress) = &app.download_progress {
                    lines.push(inspector_text(
                        format!("{} · {}", progress.stage, progress.item_name),
                        dim,
                        width,
                    ));
                }
                lines.push(inspector_text(
                    "Enter versions · i install · r refresh",
                    accent,
                    width,
                ));
            } else {
                lines.push(inspector_text("No hub source selected.", text, width));
                lines.push(inspector_text("H adds a source · r refreshes", dim, width));
            }
        }
        Tab::Settings => {
            if let Some(row) = app.settings_rows.get(app.settings_index) {
                lines.push(inspector_text(row.label.clone(), text, width));
                lines.push(inspector_text(row.section.to_string(), accent, width));
                lines.push(inspector_text(
                    format!("{} · {}", setting_kind_label(row.kind), row.value),
                    dim,
                    width,
                ));
                lines.push(inspector_text(row.help.clone(), dim, width));
            } else {
                lines.push(inspector_text("No setting selected.", text, width));
            }
            lines.push(inspector_text("Enter/Space edit · ←/→ cycle", dim, width));
            lines.push(inspector_text("d doctor · / search", dim, width));
        }
        Tab::Logs => {
            if focused {
                let game = app.selected_game();
                lines.push(inspector_text(
                    format!(
                        "game {}",
                        game.map(|game| game.title.as_str()).unwrap_or("none selected")
                    ),
                    text,
                    width,
                ));
                if let Some(game) = game {
                    lines.push(inspector_text(
                        format!("exe {}", shorten_home(&game.executable)),
                        dim,
                        width,
                    ));
                    lines.push(inspector_text(
                        format!("container {} · driver {}", game.container, game.driver),
                        dim,
                        width,
                    ));
                }
                let container = app.selected_container_info();
                lines.push(inspector_text(
                    format!(
                        "container {}",
                        container
                            .map(|container| container.name.as_str())
                            .unwrap_or("none selected")
                    ),
                    dim,
                    width,
                ));
                if let Some(container) = container {
                    lines.push(inspector_text(
                        format!(
                            "arch {} · {}",
                            container.arch.as_str(),
                            shorten_home(&container.path.display().to_string())
                        ),
                        dim,
                        width,
                    ));
                }
                lines.push(inspector_text(
                    format!(
                        "driver {}",
                        app.selected_driver_name().unwrap_or("none selected")
                    ),
                    dim,
                    width,
                ));
                lines.push(inspector_text("Tab leaves the inspector", accent, width));
            } else {
                // Newest first so the compact one-row pane shows the latest line.
                for line in app.log.iter().rev().take(8) {
                    lines.push(inspector_text(line.clone(), dim, width));
                }
                if lines.len() < 4 {
                    lines.push(inspector_text("Tab focuses the inspector", accent, width));
                }
            }
        }
    }

    // Keep at least seven real rows for the expanded pane. These extras pick up
    // the cockpit state that the tab-specific block did not already cover.
    let verdict = match &app.driver_test {
        Some(report) if report.ok => "ok",
        Some(_) => "failed",
        None => "untested",
    };
    let selected_driver = app.selected_driver_name().unwrap_or("no driver");
    let last_log = app
        .log
        .last()
        .cloned()
        .unwrap_or_else(|| "log empty".to_string());
    let extras = [
        inspector_text(
            format!(
                "session {} · {} games",
                app.session.mode.label(),
                app.games.len()
            ),
            dim,
            width,
        ),
        inspector_text(
            format!("root {}", shorten_home(&app.paths.root().display().to_string())),
            dim,
            width,
        ),
        inspector_text(
            format!(
                "containers {}/{} running",
                app.running_count(),
                app.containers.len()
            ),
            dim,
            width,
        ),
        inspector_text(format!("driver {selected_driver} · ICD {verdict}"), dim, width),
        inspector_text(
            format!(
                "{} hub sources · {} profile errors",
                app.hub_sources.len(),
                app.errors.len()
            ),
            dim,
            width,
        ),
        inspector_text(format!("log {last_log}"), dim, width),
        inspector_text(
            if app.inspector_expanded {
                "i compact · z nav · ? help"
            } else {
                "i expand · z nav · ? help"
            },
            accent,
            width,
        ),
    ];
    for line in extras {
        if lines.len() >= 7 {
            break;
        }
        lines.push(line);
    }

    lines
}

fn draw_status(frame: &mut Frame, area: Rect, app: &App, theme: &Theme, narrow: bool) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mode = match app.mode() {
        Mode::Normal => "NORMAL",
        Mode::Edit => "EDIT",
        Mode::Busy => "BUSY",
    };
    let hints = status_hints(app);
    let mut lines = widgets::status_bar(
        mode,
        &app.launch_target(),
        &hints,
        area.width,
        narrow,
        theme,
    );
    if lines.is_empty() {
        lines.push(Line::from(""));
    }
    frame.render_widget(Paragraph::new(lines).style(theme.base()), area);
}

fn status_hints(app: &App) -> Vec<(&'static str, &'static str)> {
    // Essentials first: the status bar keeps the leading hints and drops the
    // tail when a narrow terminal runs out of room.
    let mut hints: Vec<(&str, &str)> = vec![
        ("1-6", "tab"),
        ("Tab", "pane"),
        ("z", "nav"),
        ("?", "help"),
        ("q", "quit"),
    ];
    match app.tab {
        Tab::Launch => {
            hints.push(("Enter", "launch"));
            hints.push(("↑↓/jk", "nav"));
            hints.push(("t", "tweaks"));
        }
        Tab::Containers => {
            hints.push(("Enter", "desktop"));
            hints.push(("f/w/g/c", "tools"));
            hints.push(("k", "kill"));
            hints.push(("d/y/x", "defaults"));
        }
        Tab::Drivers => {
            hints.push(("Enter/v", "test ICD"));
            hints.push(("i", "import"));
            hints.push(("r", "refresh"));
        }
        Tab::Settings => {
            hints.push(("↑↓/jk", "row"));
            hints.push(("←/→", "value"));
            hints.push(("Enter", "edit"));
            hints.push(("d", "doctor"));
        }
        Tab::Hub => {
            hints.push(("Enter", "versions"));
            hints.push(("i", "install"));
            hints.push(("r", "refresh"));
            hints.push(("c", "category"));
            hints.push(("/", "search"));
            hints.push(("H", "source"));
        }
        Tab::Logs => {
            hints.push(("↑↓/jk", "scroll"));
            hints.push(("←/→", "filter"));
        }
    }
    hints
}

// ── overlays ────────────────────────────────────────────────────────────────

fn draw_modal(frame: &mut Frame, area: Rect, form: &Form, theme: &Theme) {
    let popup = centered_rect(area, 64, 55, 24, 7);
    if popup.width == 0 || popup.height == 0 {
        return;
    }
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title(Span::styled(
            format!(" {} ", form.title),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ))
        .style(theme.pane());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines: Vec<Line> = Vec::new();
    for (index, field) in form.fields.iter().enumerate() {
        let active = index == form.active;
        let value_style = if active {
            Style::default()
                .bg(theme.accent)
                .fg(theme.bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };
        let label_style = if active {
            Style::default().fg(theme.accent)
        } else {
            Style::default().fg(theme.dim)
        };
        let mut value = shorten_home(&field.value);
        if active && field.choices.is_empty() {
            value.push('▌');
        }
        let mut spans = vec![
            Span::styled(format!("{:<14}", format!("{}:", field.label)), label_style),
            Span::styled(value, value_style),
        ];
        if !field.choices.is_empty() {
            spans.push(Span::styled("  [←/→]", Style::default().fg(theme.dim)));
        }
        lines.push(Line::from(spans));
        if !field.hint.is_empty() && active {
            lines.push(Line::from(Span::styled(
                format!("  {}", field.hint),
                Style::default().fg(theme.dim),
            )));
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        form.hint.clone(),
        Style::default().fg(theme.warn),
    )));
    if let Some(error) = &form.error {
        lines.push(Line::from(Span::styled(
            format!("error: {error}"),
            Style::default()
                .fg(theme.danger)
                .add_modifier(Modifier::BOLD),
        )));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .style(theme.pane())
            .wrap(Wrap { trim: false }),
        inner,
    );
}

fn draw_tweaks_editor(frame: &mut Frame, area: Rect, editor: &TweaksEditor, theme: &Theme) {
    let popup = centered_rect(area, 74, 84, 40, 10);
    if popup.width == 0 || popup.height == 0 {
        return;
    }
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title(Span::styled(
            format!(
                " {} · {}/{} ",
                editor.title,
                editor.active + 1,
                editor.fields.len()
            ),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ))
        .style(theme.pane());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height == 0 {
        return;
    }
    let chunks = Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).split(inner);
    let visible = chunks[0].height as usize;
    let scroll = if visible == 0 || editor.fields.is_empty() {
        editor.scroll.min(editor.fields.len())
    } else if editor.active < editor.scroll {
        editor.active
    } else if editor.active >= editor.scroll + visible {
        editor.active + 1 - visible
    } else {
        editor.scroll
    };
    let end = (scroll + visible).min(editor.fields.len());
    let mut lines: Vec<Line> = Vec::with_capacity(end.saturating_sub(scroll));
    for (index, tweak) in editor
        .fields
        .iter()
        .enumerate()
        .skip(scroll)
        .take(end.saturating_sub(scroll))
    {
        let active = index == editor.active;
        let value_style = if active {
            Style::default()
                .bg(theme.accent)
                .fg(theme.bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };
        let label_style = if active {
            Style::default().fg(theme.accent)
        } else {
            Style::default().fg(theme.dim)
        };
        let mut value = shorten_home(&tweak.value);
        if tweak.kind == TweakFieldKind::Choice && value.is_empty() {
            value = "(default)".to_string();
        }
        if active && tweak.kind == TweakFieldKind::Text {
            value.push('▌');
        }
        let mut spans = vec![
            Span::styled(format!("{:<22}", format!("{}:", tweak.label)), label_style),
            Span::styled(value, value_style),
        ];
        if tweak.kind == TweakFieldKind::Choice {
            spans.push(Span::styled("  [←/→]", Style::default().fg(theme.dim)));
        }
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines).style(theme.pane()), chunks[0]);

    let mut footer = vec![Line::from(Span::styled(
        editor.hint.clone(),
        Style::default().fg(theme.dim),
    ))];
    if let Some(error) = &editor.error {
        footer.push(Line::from(Span::styled(
            format!("error: {error}"),
            Style::default()
                .fg(theme.danger)
                .add_modifier(Modifier::BOLD),
        )));
    } else if let Some(tweak) = editor.fields.get(editor.active) {
        footer.push(Line::from(Span::styled(
            tweak.hint.clone(),
            Style::default().fg(theme.dim),
        )));
    }
    frame.render_widget(
        Paragraph::new(footer)
            .style(theme.pane())
            .wrap(Wrap { trim: true }),
        chunks[1],
    );
}

fn draw_version_picker(frame: &mut Frame, area: Rect, picker: &VersionPicker, theme: &Theme) {
    let popup = centered_rect(area, 72, 70, 40, 9);
    if popup.width == 0 || popup.height == 0 {
        return;
    }
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title(Span::styled(
            format!(" Releases · {} ", picker.source.name),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ))
        .style(theme.pane());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    if picker.loading {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "Loading releases…",
                    Style::default().fg(theme.accent),
                )),
                Line::from(Span::styled(
                    "The lookup runs in the background; Esc closes.",
                    Style::default().fg(theme.dim),
                )),
            ]),
            inner,
        );
        return;
    }
    if let Some(error) = &picker.error {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    format!("error: {error}"),
                    Style::default().fg(theme.danger),
                )),
                Line::from(Span::styled(
                    "Esc close · i latest release",
                    Style::default().fg(theme.dim),
                )),
            ])
            .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    }
    if picker.versions.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "No releases found.",
                    Style::default().fg(theme.text),
                )),
                Line::from(Span::styled(
                    "Esc close · i latest release",
                    Style::default().fg(theme.dim),
                )),
            ]),
            inner,
        );
        return;
    }

    let chunks = Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).split(inner);
    let items: Vec<ListItem> = picker
        .versions
        .iter()
        .map(|version| {
            let mut title = vec![Span::styled(
                version.tag.clone(),
                Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
            )];
            if let Some(published) = version.published_at.as_deref() {
                title.push(Span::raw("  "));
                title.push(Span::styled(
                    published_label(published),
                    Style::default().fg(theme.dim),
                ));
            }
            ListItem::new(vec![
                Line::from(title),
                Line::from(Span::styled(
                    version_assets(picker, version),
                    Style::default().fg(theme.dim),
                )),
            ])
        })
        .collect();
    let list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(theme.accent)
                .fg(theme.bg)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");
    let mut state = ListState::default().with_selected(Some(picker.selected));
    frame.render_stateful_widget(list, chunks[0], &mut state);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "Up/Down select · Enter install exact tag · i latest · Esc close",
            Style::default().fg(theme.dim),
        )))
        .wrap(Wrap { trim: true }),
        chunks[1],
    );
}

fn inspector_empty(frame: &mut Frame, area: Rect, text: &str, theme: &Theme) {
    let block = widgets::pane("Inspector", false, theme);
    frame.render_widget(
        Paragraph::new(widgets::empty_state(text, theme))
            .block(block)
            .style(theme.pane()),
        area,
    );
}

// ── small helpers ──────────────────────────────────────────────────────────

fn field(label: &str, value: &str, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<12}"), Style::default().fg(theme.dim)),
        Span::styled(value.to_string(), Style::default().fg(theme.text)),
    ])
}

fn search_line(label: &str, value: &str, focused: bool, theme: &Theme) -> Line<'static> {
    let mut text = value.to_string();
    if focused {
        text.push('▌');
    }
    Line::from(vec![
        Span::styled(format!(" {label}: "), Style::default().fg(theme.accent)),
        Span::styled(
            if text.is_empty() {
                "(press / to search)".to_string()
            } else {
                text
            },
            Style::default().fg(if focused { theme.text } else { theme.dim }),
        ),
    ])
}

fn centered_rect(
    area: Rect,
    percent_x: u32,
    percent_y: u32,
    min_width: u16,
    min_height: u16,
) -> Rect {
    if area.width == 0 || area.height == 0 {
        return area;
    }
    let width = ((area.width as u32 * percent_x) / 100)
        .max(u32::from(min_width))
        .min(u32::from(area.width)) as u16;
    let height = ((area.height as u32 * percent_y) / 100)
        .max(u32::from(min_height))
        .min(u32::from(area.height)) as u16;
    Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    }
}

fn progress_ratio(progress: &DownloadProgress) -> f64 {
    if let Some(percent) = progress.percent {
        return (percent as f64 / 100.0).clamp(0.0, 1.0);
    }
    if progress.stage == "Downloading" {
        0.5
    } else {
        1.0
    }
}

fn ok_label(ok: bool) -> &'static str {
    if ok {
        "ok"
    } else {
        "failed"
    }
}

fn driver_location(driver: &tdeck_core::DriverProfile) -> String {
    if driver.kind == tdeck_core::DriverKind::System {
        "host Vulkan".to_string()
    } else {
        shorten_home(&driver.path.display().to_string())
    }
}

fn published_label(value: &str) -> String {
    value
        .split('T')
        .next()
        .filter(|date| !date.is_empty())
        .unwrap_or(value)
        .to_string()
}

/// Human-readable release-asset size, or `-` when GitHub omits it.
fn asset_size(size: Option<u64>) -> String {
    size.map(format_size).unwrap_or_else(|| "-".to_string())
}

fn format_size(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn version_assets(picker: &VersionPicker, version: &ReleaseVersion) -> String {
    if version.assets.is_empty() {
        return if is_box64_source(&picker.source) {
            "(source build)".to_string()
        } else {
            "(no suitable asset)".to_string()
        };
    }
    version
        .assets
        .iter()
        .map(|asset| asset.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn is_box64_source(source: &HubSource) -> bool {
    source.name.eq_ignore_ascii_case("box64")
        || source
            .repo
            .as_deref()
            .map(|repo| {
                repo.rsplit('/')
                    .next()
                    .unwrap_or("")
                    .eq_ignore_ascii_case("box64")
            })
            .unwrap_or(false)
}

/// Replace a leading `$HOME` with `~` so paths stay short.
///
/// The header keeps this narrow helper; every other path goes through
/// [`shorten_home`], which also rewrites home prefixes in the middle of a line.
fn shorten_root(path: &str, home: Option<&str>) -> String {
    match home.filter(|home| !home.is_empty()) {
        Some(_) => shorten_home(path),
        None => path.to_string(),
    }
}

/// Keep the tail of a long path so the container name stays visible.
fn truncate_start(text: &str, width: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= width {
        return text.to_string();
    }
    if width <= 3 {
        return ".".repeat(width);
    }
    let tail: String = chars[chars.len() - (width - 3)..].iter().collect();
    format!("...{tail}")
}

/// Truncate from the right, appending an ellipsis when it does not fit.
fn truncate_end(text: &str, width: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= width {
        return text.to_string();
    }
    if width <= 3 {
        return ".".repeat(width);
    }
    let head: String = chars[..width - 3].iter().collect();
    format!("{head}...")
}

#[cfg(test)]
mod tests {
    use super::{draw, shorten_root, truncate_end, truncate_start};
    use crate::app::{App, Tab};
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::Terminal;
    use tdeck_core::hub::DownloadProgress;
    use tdeck_core::DeckPaths;

    fn render_app(cols: u16, rows: u16) -> (tempfile::TempDir, App, Terminal<TestBackend>) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let mut app = App::new(paths).unwrap();
        app.update_width(cols);
        let backend = TestBackend::new(cols, rows);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        (tmp, app, terminal)
    }

    fn row_text(buffer: &Buffer, y: u16, cols: u16) -> String {
        let mut text = String::new();
        for x in 0..cols {
            text.push_str(buffer[(x, y)].symbol());
        }
        text
    }

    fn rows_text(buffer: &Buffer, cols: u16, rows: u16) -> Vec<String> {
        (0..rows).map(|y| row_text(buffer, y, cols)).collect()
    }

    /// The one row that carries `[1] … [6]`; density depends on the width.
    fn tab_row(text: &[String]) -> &String {
        text.iter()
            .find(|line| {
                Tab::ALL
                    .iter()
                    .all(|tab| line.contains(&format!("[{}]", tab.number())))
            })
            .expect("every tab number is visible")
    }

    /// Top border row and bottom border row of the bottom inspector pane.
    fn inspector_bounds(text: &[String]) -> (usize, usize) {
        let top = text
            .iter()
            .position(|line| line.contains("Inspector"))
            .expect("inspector pane title");
        let bottom = text
            .iter()
            .enumerate()
            .skip(top + 1)
            .find(|(_, line)| line.contains('└'))
            .map(|(index, _)| index)
            .expect("inspector bottom border");
        (top, bottom)
    }

    /// Rows between the inspector borders that carry any visible text.
    fn inspector_content_rows(text: &[String], top: usize, bottom: usize) -> usize {
        text[top + 1..bottom]
            .iter()
            .filter(|line| {
                let chars: Vec<char> = line.chars().collect();
                chars.len() > 2 && chars[1..chars.len() - 1].iter().any(|c| !c.is_whitespace())
            })
            .count()
    }

    #[test]
    fn cockpit_renders_at_three_sizes() {
        for (cols, rows) in [(55u16, 24u16), (90, 28), (130, 36)] {
            let (_tmp, _app, terminal) = render_app(cols, rows);
            let buffer = terminal.backend().buffer();
            let text = rows_text(buffer, cols, rows);

            let tabs = tab_row(&text);
            for tab in Tab::ALL {
                assert!(
                    tabs.contains(&format!("[{}]", tab.number())),
                    "tab {} missing at {cols}x{rows}: {tabs:?}",
                    tab.number()
                );
            }
            if cols >= 125 {
                for tab in Tab::ALL {
                    assert!(
                        tabs.contains(tab.title()),
                        "full label {:?} missing at {cols}x{rows}: {tabs:?}",
                        tab.title()
                    );
                }
            }

            let normal_rows: Vec<usize> = text
                .iter()
                .enumerate()
                .filter(|(_, line)| line.contains("NORMAL"))
                .map(|(index, _)| index)
                .collect();
            assert!(
                !normal_rows.is_empty(),
                "status bar missing at {cols}x{rows}"
            );
            for &row in &normal_rows {
                assert!(
                    text[row].chars().count() <= cols as usize,
                    "status line wider than {cols} at {cols}x{rows}"
                );
            }

            // Narrow terminals (<105 cols) get a two-row status bar.
            let status_rows = if cols < 105 { 2 } else { 1 };
            let bottom = rows as usize - 1;
            assert!(
                normal_rows
                    .iter()
                    .any(|row| *row >= bottom + 1 - status_rows),
                "status bar not in the bottom {status_rows} row(s) at {cols}x{rows}"
            );
            assert!(
                !text[bottom + 1 - status_rows - 1].contains("NORMAL"),
                "status bar spills above its {status_rows}-row slot at {cols}x{rows}"
            );
        }
    }

    #[test]
    fn portrait_tab_bar_shows_all_tabs() {
        for (cols, rows) in [(60u16, 32u16), (78, 36), (85, 30)] {
            let (_tmp, _app, terminal) = render_app(cols, rows);
            let text = rows_text(terminal.backend().buffer(), cols, rows);
            let tabs = tab_row(&text);

            for tab in Tab::ALL {
                // Full labels need 125 columns, medium 82; 78 stays compact.
                let label = if cols >= 125 {
                    tab.title()
                } else if cols >= 82 {
                    tab.medium_title()
                } else {
                    tab.compact_title()
                };
                let expected = format!("[{}] {label}", tab.number());
                assert!(
                    tabs.contains(&expected),
                    "expected {expected:?} at {cols}x{rows}: {tabs:?}"
                );
            }
            assert!(
                !tabs.contains('‹') && !tabs.contains('›'),
                "all six tabs fit at {cols}x{rows}: {tabs:?}"
            );
        }
    }

    #[test]
    fn hub_tab_renders_sources_and_progress() {
        let (cols, rows) = (90u16, 28u16);
        let (_tmp, mut app, mut terminal) = render_app(cols, rows);
        app.set_tab(Tab::Hub);
        terminal.draw(|frame| draw(frame, &app)).unwrap();

        let text = rows_text(terminal.backend().buffer(), cols, rows).join("\n");
        assert!(text.contains("Remote Hub"), "hub header missing: {text}");
        assert!(text.contains("Hub sources"), "hub pane missing: {text}");
        let source_name = app
            .hub_sources
            .first()
            .map(|source| source.name.clone())
            .expect("built-in hub sources");
        assert!(
            text.contains(&source_name),
            "hub source {source_name:?} missing: {text}"
        );

        app.download_progress = Some(DownloadProgress {
            item_name: "hangover-termux".to_string(),
            stage: "Downloading".to_string(),
            percent: Some(40.0),
            downloaded_bytes: 1024,
            total_bytes: Some(2048),
            speed_bps: 512,
        });
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text = rows_text(terminal.backend().buffer(), cols, rows).join("\n");
        assert!(
            text.contains("Downloading"),
            "download stage missing: {text}"
        );
    }

    #[test]
    fn drivers_tab_renders_icd_panel() {
        let (cols, rows) = (90u16, 28u16);
        let (_tmp, mut app, mut terminal) = render_app(cols, rows);
        app.set_tab(Tab::Drivers);
        terminal.draw(|frame| draw(frame, &app)).unwrap();

        let text = rows_text(terminal.backend().buffer(), cols, rows).join("\n");
        assert!(text.contains("Drivers"), "drivers pane missing: {text}");
        assert!(text.contains("ICD Test"), "ICD panel missing: {text}");
    }

    #[test]
    fn portrait_inspector_has_seven_rows() {
        let (cols, rows) = (78u16, 36u16);
        let (_tmp, _app, terminal) = render_app(cols, rows);
        let text = rows_text(terminal.backend().buffer(), cols, rows);

        let (top, bottom) = inspector_bounds(&text);
        let content_rows = inspector_content_rows(&text, top, bottom);
        assert!(
            content_rows >= 7,
            "inspector shows {content_rows} non-empty rows in {} inner rows: {text:#?}",
            bottom - top - 1
        );
    }

    #[test]
    fn compact_inspector_shows_one_useful_line() {
        let (cols, rows) = (78u16, 36u16);
        let (_tmp, mut app, mut terminal) = render_app(cols, rows);

        let expanded_text = rows_text(terminal.backend().buffer(), cols, rows);
        let (expanded_top, expanded_bottom) = inspector_bounds(&expanded_text);
        assert!(inspector_content_rows(&expanded_text, expanded_top, expanded_bottom) >= 7);

        app.inspector_expanded = false;
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text = rows_text(terminal.backend().buffer(), cols, rows);
        let (top, bottom) = inspector_bounds(&text);

        assert_eq!(bottom - top, 2, "compact inspector is a 3-row pane: {text:#?}");
        assert_eq!(
            inspector_content_rows(&text, top, bottom),
            1,
            "compact inspector shows one useful line: {text:#?}"
        );
        assert!(
            top > expanded_top,
            "compact inspector starts lower so the workspace grows: {top} <= {expanded_top}"
        );
    }

    #[test]
    fn status_bar_never_shows_raw_home() {
        let (cols, rows) = (90u16, 28u16);
        let (_tmp, mut app, mut terminal) = render_app(cols, rows);
        app.set_tab(Tab::Logs);
        app.log("/data/data/com.termux/files/home/.local/share/tdeck/drivers/turnip");
        terminal.draw(|frame| draw(frame, &app)).unwrap();

        let text = rows_text(terminal.backend().buffer(), cols, rows).join("\n");
        assert!(text.contains('~'), "log line was not shortened: {text}");
        assert!(
            !text.contains("/data/data/com.termux/files/home"),
            "raw home path leaked into the cockpit: {text}"
        );
    }

    #[test]
    fn settings_tab_renders_rows() {
        let (_tmp, mut app, _terminal) = render_app(90, 28);
        app.set_tab(Tab::Settings);
        let index = app
            .settings_rows
            .iter()
            .position(|row| row.label == "DPI")
            .expect("DPI setting exists");
        app.settings_index = index;
        app.settings_scroll = index.saturating_sub(1);

        let backend = TestBackend::new(90, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text = rows_text(terminal.backend().buffer(), 90, 28);
        assert!(
            text.iter().any(|line| line.contains("DPI")),
            "settings row not rendered: {text:?}"
        );
    }

    #[test]
    fn roots_under_home_are_shortened() {
        let home = Some("/data/data/com.termux/files/home");
        assert_eq!(shorten_root("/data/data/com.termux/files/home", home), "~");
        assert_eq!(
            shorten_root("/data/data/com.termux/files/home/.local/share/tdeck", home),
            "~/.local/share/tdeck"
        );
        assert_eq!(shorten_root("/sdcard/tdeck", home), "/sdcard/tdeck");
        assert_eq!(shorten_root("/home/other", Some("")), "/home/other");
        assert_eq!(shorten_root("/home/other", None), "/home/other");
    }

    #[test]
    fn long_paths_keep_the_tail_and_show_an_ellipsis() {
        let path = "/data/data/com.termux/files/home/.local/share/tdeck/containers/default";
        let shortened = truncate_start(path, 24);
        assert_eq!(shortened.chars().count(), 24);
        assert!(shortened.starts_with("..."));
        assert!(shortened.ends_with("/containers/default"));
        assert_eq!(truncate_start("short", 24), "short");
        assert_eq!(truncate_start("abcdef", 3), "...");
    }

    #[test]
    fn long_labels_keep_the_head() {
        assert_eq!(truncate_end("abcdef", 3), "...");
        assert_eq!(truncate_end("short", 24), "short");
        assert_eq!(truncate_end("abcdefgh", 6), "abc...");
    }
}
