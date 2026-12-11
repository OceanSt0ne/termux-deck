//! Rendering of the terminal launcher.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, Gauge, List, ListItem, ListState, Paragraph, Tabs, Wrap,
};
use ratatui::Frame;

use crate::app::{
    hub_kind_label, App, Form, Tab, TweakFieldKind, TweaksEditor, VersionPicker,
};
use tdeck_core::hub::{DownloadProgress, HubSource, ReleaseVersion};

const ACCENT: Color = Color::Cyan;
const WARN: Color = Color::Yellow;
const DIM: Color = Color::DarkGray;

/// Upper bound for ICD test output lines shown in the Drivers detail panel.
const MAX_DRIVER_OUTPUT_LINES: usize = 10;

const LOGO: [&str; 3] = [
    "╔╦╗╔═╗╦═╗╔╦╗╦ ╦═╗ ╔╦╗╔═╗╔═╗╦╔═",
    " ║ ║╣ ╠╦╝ ║ ║ ║ ║  ║║║║╣ ║  ╠╩╗",
    " ╩ ╚═╝╩╚═ ╩ ╚═╝╩═╝ ═╩╝╚═╝╚═╝╩ ╩",
];

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let show_progress = app.download_progress.is_some();
    let mut constraints = vec![
        Constraint::Length(4),
        Constraint::Length(1),
        Constraint::Min(0),
    ];
    if show_progress {
        constraints.push(Constraint::Length(3));
    }
    constraints.push(Constraint::Length(2));
    let rows = Layout::vertical(constraints).split(area);

    draw_header(frame, rows[0], app);
    draw_tabs(frame, rows[1], app);
    match app.tab {
        Tab::Library => draw_library(frame, rows[2], app),
        Tab::Containers => draw_containers(frame, rows[2], app),
        Tab::Drivers => draw_drivers(frame, rows[2], app),
        Tab::Hub => draw_hub(frame, rows[2], app),
        Tab::Logs => draw_logs(frame, rows[2], app),
    }
    if show_progress {
        draw_progress(frame, rows[3], app);
    }
    draw_footer(frame, rows[rows.len() - 1], app);

    if let Some(form) = &app.modal {
        draw_modal(frame, area, form);
    }
    if let Some(editor) = &app.tweaks_editor {
        draw_tweaks_editor(frame, area, editor);
    }
    if let Some(picker) = &app.version_picker {
        draw_version_picker(frame, area, picker);
    }
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let columns = Layout::horizontal([Constraint::Length(38), Constraint::Min(0)]).split(area);
    let home = std::env::var("HOME").ok();
    let root = shorten_root(&app.paths.root().display().to_string(), home.as_deref());

    let logo: Vec<Line> = LOGO
        .iter()
        .map(|line| {
            Line::from(Span::styled(
                *line,
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ))
        })
        .collect();
    frame.render_widget(Paragraph::new(logo), columns[0]);

    let summary = vec![
        Line::from(Span::styled(
            "native game launcher for Termux",
            Style::default().fg(Color::White),
        )),
        Line::from(vec![
            Span::styled("session ", Style::default().fg(DIM)),
            Span::styled(app.session.mode.label(), Style::default().fg(ACCENT)),
            Span::raw("   "),
            Span::styled("library ", Style::default().fg(DIM)),
            Span::raw(format!("{} games", app.games.len())),
        ]),
        Line::from(vec![
            Span::styled("drivers ", Style::default().fg(DIM)),
            Span::raw(format!("{}", app.drivers.len())),
            Span::raw("   "),
            Span::styled("containers ", Style::default().fg(DIM)),
            Span::raw(format!("{}", app.containers.len())),
            Span::raw("   "),
            Span::styled("root ", Style::default().fg(DIM)),
            Span::raw(root),
        ]),
    ];
    frame.render_widget(Paragraph::new(summary), columns[1]);
}

/// Replace a leading `$HOME` with `~` so the header root stays short.
fn shorten_root(path: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|home| !home.is_empty()) else {
        return path.to_string();
    };
    if path == home {
        return "~".to_string();
    }
    match path.strip_prefix(home).and_then(|rest| rest.strip_prefix('/')) {
        Some(rest) => format!("~/{rest}"),
        None => path.to_string(),
    }
}

/// Shorten a driver path under `$HOME` the same way the header root does.
fn shorten_driver_path(path: &str, home: Option<&str>) -> String {
    shorten_root(path, home)
}

/// Location shown for a driver, shared by the list row and the details pane.
fn driver_location(driver: &tdeck_core::DriverProfile, home: Option<&str>) -> String {
    if driver.kind == tdeck_core::DriverKind::System {
        "host Vulkan".to_string()
    } else {
        shorten_driver_path(&driver.path.display().to_string(), home)
    }
}

fn draw_tabs(frame: &mut Frame, area: Rect, app: &App) {
    let tabs = [
        Tab::Library,
        Tab::Containers,
        Tab::Drivers,
        Tab::Hub,
        Tab::Logs,
    ]
    .iter()
        .map(|tab| format!("[{}] {}", tab.number(), tab.title()))
        .collect::<Vec<_>>();
    let tabs = Tabs::new(tabs)
        .select(app.tab.number().saturating_sub(1))
        .style(Style::default().fg(DIM))
        .highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
        .divider(" · ");
    frame.render_widget(tabs, area);
}

fn draw_library(frame: &mut Frame, area: Rect, app: &App) {
    let columns =
        Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).split(area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(DIM))
        .title(" Games ");
    if app.games.is_empty() {
        let hint = Paragraph::new(vec![
            Line::from("No game profiles yet."),
            Line::from(""),
            Line::from(Span::styled(
                format!("put <id>.toml into {}", app.paths.games_dir().display()),
                Style::default().fg(DIM),
            )),
        ])
        .block(block)
        .wrap(Wrap { trim: true });
        frame.render_widget(hint, columns[0]);
        draw_details(frame, columns[1], app, None);
        return;
    }

    let items: Vec<ListItem> = app
        .games
        .iter()
        .map(|game| {
            let driver_ok = app.drivers.iter().any(|d| d.name == game.driver);
            ListItem::new(vec![
                Line::from(Span::styled(
                    game.title.clone(),
                    Style::default().add_modifier(Modifier::BOLD),
                )),
                Line::from(vec![
                    Span::styled(
                        if driver_ok { "  " } else { "! " },
                        Style::default().fg(WARN),
                    ),
                    Span::styled(
                        format!("{} · {}", game.driver, game.container),
                        Style::default().fg(DIM),
                    ),
                ]),
            ])
        })
        .collect();

    let list = List::new(items)
        .block(block)
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(20, 55, 70))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");
    let mut state = ListState::default().with_selected(Some(app.selected));
    frame.render_stateful_widget(list, columns[0], &mut state);

    draw_details(frame, columns[1], app, app.selected_game());
}

fn draw_details(frame: &mut Frame, area: Rect, app: &App, game: Option<&tdeck_core::GameConfig>) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(DIM))
        .title(" Details ");

    let Some(game) = game else {
        frame.render_widget(
            Paragraph::new("Select a game.")
                .style(Style::default().fg(DIM))
                .block(block),
            area,
        );
        return;
    };

    let container = app.containers.iter().find(|c| c.name == game.container);
    let driver = app.drivers.iter().find(|d| d.name == game.driver);
    let mut lines = vec![
        Line::from(Span::styled(
            game.title.clone(),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(game.id.clone(), Style::default().fg(DIM))),
        Line::from(""),
        field("Executable", &game.executable),
    ];
    if let Some(description) = &game.description {
        lines.push(field("About", description));
    }
    lines.push(field(
        "Container",
        &match container {
            Some(c) => format!("{} ({}, {} games)", c.name, c.arch.as_str(), c.game_count),
            None => format!("{} (missing)", game.container),
        },
    ));
    lines.push(field(
        "Driver",
        &match driver {
            Some(d) => format!("{} ({})", d.name, d.kind.as_str()),
            None => format!("{} (missing)", game.driver),
        },
    ));
    lines.push(field("DXVK", game.dxvk.as_deref().unwrap_or("not managed")));
    lines.push(field("Runner", &game.runner));
    lines.push(field("Resolution", &game.resolution));
    lines.push(field("Wine arch", game.arch.as_str()));

    if !game.env.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Environment",
            Style::default().fg(ACCENT),
        )));
        for (key, value) in &game.env {
            lines.push(Line::from(vec![
                Span::styled(format!("  {key}="), Style::default().fg(DIM)),
                Span::styled(value.clone(), Style::default().fg(Color::Green)),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Enter launches · e edit · t tweaks · d cycles driver · c cycles container · y cycles runner · Tab switches to Logs",
        Style::default().fg(DIM),
    )));

    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn field(label: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<12}"), Style::default().fg(DIM)),
        Span::raw(value.to_string()),
    ])
}

fn draw_containers(frame: &mut Frame, area: Rect, app: &App) {
    let columns =
        Layout::horizontal([Constraint::Percentage(46), Constraint::Percentage(54)]).split(area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(DIM))
        .title(format!(" Containers ({}) ", app.containers.len()));
    if app.containers.is_empty() {
        let hint = Paragraph::new(vec![
            Line::from("No Wine containers yet."),
            Line::from(""),
            Line::from(Span::styled(
                "Press n to create one.",
                Style::default().fg(DIM),
            )),
        ])
        .block(block)
        .wrap(Wrap { trim: true });
        frame.render_widget(hint, columns[0]);
        draw_container_details(frame, columns[1], app, None);
        return;
    }

    let items: Vec<ListItem> = app
        .containers
        .iter()
        .enumerate()
        .map(|(index, container)| {
            let status = app.container_status(index);
            let (badge, badge_style) = if status.running {
                (
                    format!("[running {} proc]", status.processes),
                    Style::default().fg(Color::Green),
                )
            } else {
                ("[stopped]".to_string(), Style::default().fg(DIM))
            };
            let defaults = container_defaults_summary(container);
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(
                        container.name.clone(),
                        Style::default().add_modifier(Modifier::BOLD),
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
                    Style::default().fg(DIM),
                )),
                Line::from(Span::styled(defaults, Style::default().fg(DIM))),
            ])
        })
        .collect();

    let list = List::new(items)
        .block(block)
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(20, 55, 70))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");
    let mut state = ListState::default().with_selected(Some(app.selected_container));
    frame.render_stateful_widget(list, columns[0], &mut state);

    draw_container_details(frame, columns[1], app, app.selected_container());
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

fn draw_container_details(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    container: Option<&tdeck_core::ContainerInfo>,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(DIM))
        .title(" Container Details ");

    let Some(container) = container else {
        frame.render_widget(
            Paragraph::new("Select a container.")
                .style(Style::default().fg(DIM))
                .block(block),
            area,
        );
        return;
    };
    let inner_width = block.inner(area).width as usize;

    let status = app
        .containers
        .iter()
        .position(|entry| entry.name == container.name)
        .map(|index| app.container_status(index))
        .unwrap_or_default();
    let status_text = if status.running {
        format!("running ({} processes)", status.processes)
    } else {
        "stopped".to_string()
    };
    let mut lines = vec![
        Line::from(Span::styled(
            container.name.clone(),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            truncate_start(&container.path.display().to_string(), inner_width),
            Style::default().fg(DIM),
        )),
        Line::from(""),
        field("Arch", container.arch.as_str()),
        field("Games", &container.game_count.to_string()),
        field("Status", &status_text),
        field(
            "Driver",
            container.default_driver.as_deref().unwrap_or("system"),
        ),
        field(
            "Runner",
            container.default_runner.as_deref().unwrap_or("default"),
        ),
        field(
            "DXVK",
            container.default_dxvk.as_deref().unwrap_or("not managed"),
        ),
        field(
            "Resolution",
            container
                .default_resolution
                .as_deref()
                .unwrap_or("1280x720"),
        ),
        field(
            "Windows",
            container
                .windows_version
                .as_deref()
                .unwrap_or("not recorded"),
        ),
        field(
            "Services",
            container.services_mode.as_deref().unwrap_or("default"),
        ),
        field(
            "Perf preset",
            container
                .default_perf_preset
                .map(|preset| preset.label())
                .unwrap_or("Balanced"),
        ),
    ];
    if !container.drive_maps.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Drives",
            Style::default().fg(ACCENT),
        )));
        for map in &container.drive_maps {
            lines.push(Line::from(vec![
                Span::styled(format!("  {}: ", map.letter), Style::default().fg(DIM)),
                Span::raw(map.target.clone()),
            ]));
        }
    }
    let actions = [
        ("Enter", "Desktop"),
        ("f", "Files"),
        ("w", "WineCfg"),
        ("g", "Regedit"),
        ("c", "Cmd"),
        ("d", "Driver"),
        ("r", "Run .exe"),
        ("y", "Runner"),
        ("x", "DXVK"),
        ("t", "Tweaks"),
        ("k", "Kill"),
        ("K", "Kill all"),
        ("n", "New"),
    ];
    let action_count = fitted_hint_count(&actions, inner_width, " · ");
    let action_line = actions[..action_count]
        .iter()
        .map(|(key, label)| format!("{key} {label}"))
        .collect::<Vec<_>>()
        .join(" · ");
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        action_line,
        Style::default().fg(DIM),
    )));

    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

/// Bordered list of isolated drivers plus the last ICD test result.
fn draw_drivers(frame: &mut Frame, area: Rect, app: &App) {
    let columns =
        Layout::horizontal([Constraint::Percentage(44), Constraint::Percentage(56)]).split(area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(DIM))
        .title(format!(" Drivers ({}) ", app.drivers.len()));
    if app.drivers.is_empty() {
        let hint = Paragraph::new(vec![
            Line::from("No drivers imported yet."),
            Line::from(""),
            Line::from(Span::styled(
                "Press i on Library to import one.",
                Style::default().fg(DIM),
            )),
        ])
        .block(block)
        .wrap(Wrap { trim: true });
        frame.render_widget(hint, columns[0]);
        draw_driver_details(frame, columns[1], app, None);
        return;
    }

    let home = std::env::var("HOME").ok();
    let items: Vec<ListItem> = app
        .drivers
        .iter()
        .map(|driver| {
            let location = driver_location(driver, home.as_deref());
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(
                        driver.name.clone(),
                        Style::default()
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("  "),
                    Span::styled(driver.kind.as_str(), Style::default().fg(ACCENT)),
                ]),
                Line::from(Span::styled(location, Style::default().fg(DIM))),
            ])
        })
        .collect();

    let list = List::new(items)
        .block(block)
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(20, 55, 70))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");
    let mut state = ListState::default().with_selected(Some(app.selected_driver));
    frame.render_stateful_widget(list, columns[0], &mut state);

    draw_driver_details(frame, columns[1], app, app.drivers.get(app.selected_driver));
}

fn draw_driver_details(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    driver: Option<&tdeck_core::DriverProfile>,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(DIM))
        .title(" Driver Details ");

    let Some(driver) = driver else {
        frame.render_widget(
            Paragraph::new("Select a driver.")
                .style(Style::default().fg(DIM))
                .block(block),
            area,
        );
        return;
    };

    let home = std::env::var("HOME").ok();
    let location = driver_location(driver, home.as_deref());
    let mut lines = vec![
        Line::from(Span::styled(
            driver.name.clone(),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        field("Kind", driver.kind.as_str()),
        field("API", &driver.api_version),
        field("Path", &location),
    ];

    if let Some(report) = &app.driver_test {
        let verdict = if report.ok { "OK" } else { "FAILED" };
        let verdict_style = if report.ok {
            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
        };
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Result",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        )));
        lines.push(field("State", &app.driver_test_driver));
        lines.push(Line::from(vec![
            Span::styled(format!("{:<12}", "Verdict"), Style::default().fg(DIM)),
            Span::styled(verdict, verdict_style),
        ]));
        lines.push(field("ICD", ok_label(report.icd_ok)));
        lines.push(field("Library", ok_label(report.library_ok)));
        lines.push(field("Vulkaninfo", ok_label(report.vulkaninfo_ok)));
        if let Some(code) = report.exit_code {
            lines.push(field("Exit code", &code.to_string()));
        }
        if !report.message.is_empty() {
            lines.push(field("Message", &report.message));
        }
        if !report.output.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Output",
                Style::default().fg(ACCENT),
            )));
            for output in report.output.lines().take(MAX_DRIVER_OUTPUT_LINES) {
                lines.push(Line::from(Span::styled(
                    format!("  {output}"),
                    Style::default().fg(DIM),
                )));
            }
        }
    }

    let system = tdeck_core::system_wine_candidates();
    if !system.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "SYSTEM RUNNERS",
            Style::default().fg(ACCENT),
        )));
        for wine in system.iter().take(4) {
            lines.push(Line::from(vec![
                Span::styled(format!("  {} → ", wine.label), Style::default().fg(DIM)),
                Span::raw(shorten_root(
                    &wine.wine.display().to_string(),
                    home.as_deref(),
                )),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "v test ICD · Up/Down select",
        Style::default().fg(DIM),
    )));

    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn ok_label(ok: bool) -> &'static str {
    if ok {
        "ok"
    } else {
        "failed"
    }
}

fn draw_hub(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(DIM))
        .title(format!(
            " Remote Hub - {} sources · v pick version · i latest ",
            app.hub_sources.len()
        ));

    if app.hub_sources.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from("No hub sources available."),
                Line::from(""),
                Line::from(Span::styled(
                    "Press / to install a custom owner/repo or URL.",
                    Style::default().fg(DIM),
                )),
            ])
            .block(block)
            .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let items: Vec<ListItem> = app
        .hub_sources
        .iter()
        .map(|source| {
            let kind_style = match source.kind {
                tdeck_core::HubKind::Driver => Style::default().fg(ACCENT),
                tdeck_core::HubKind::Runner => Style::default().fg(Color::Green),
                tdeck_core::HubKind::Dxvk => Style::default().fg(Color::Magenta),
            };
            let location = source
                .repo
                .as_deref()
                .or(source.url.as_deref())
                .unwrap_or("no repo or URL");
            let mut lines = vec![
                Line::from(vec![
                    Span::styled(
                        source.name.clone(),
                        Style::default()
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("  "),
                    Span::styled(hub_kind_label(source.kind), kind_style),
                ]),
                Line::from(Span::styled(location.to_string(), Style::default().fg(DIM))),
            ];
            if let Some(description) = &source.description {
                lines.push(Line::from(Span::styled(
                    description.clone(),
                    Style::default().fg(DIM),
                )));
            }
            ListItem::new(lines)
        })
        .collect();

    let list = List::new(items)
        .block(block)
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(20, 55, 70))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");
    let mut state = ListState::default().with_selected(Some(app.selected_hub));
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_logs(frame: &mut Frame, area: Rect, app: &App) {
    let title = if app.launching {
        " Launch log — running ".to_string()
    } else {
        " Launch log ".to_string()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if app.launching { ACCENT } else { DIM }))
        .title(title);
    let inner_height = area.height.saturating_sub(2) as usize;
    let lines: Vec<Line> = app
        .log
        .iter()
        .map(|line| {
            let style = if line.starts_with("[stderr]") {
                Style::default().fg(WARN)
            } else if line.starts_with("launch failed") {
                Style::default().fg(Color::Red)
            } else if line.starts_with("── ") {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            Line::from(Span::styled(line.clone(), style))
        })
        .collect();
    let scroll = lines.len().saturating_sub(inner_height.max(1)) as u16;
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .scroll((scroll, 0))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn draw_progress(frame: &mut Frame, area: Rect, app: &App) {
    let Some(progress) = &app.download_progress else {
        return;
    };
    let frame_index = (app.progress_started_at.elapsed().as_millis() / 120) as usize;
    let gauge = Gauge::default()
        .gauge_style(Style::default().fg(ACCENT))
        .ratio(progress_ratio(progress, frame_index))
        .label(Span::raw(progress_label(progress, frame_index)));
    // Center the bar inside the reserved three-row slot.
    let gauge_area = Rect {
        y: area.y + area.height / 2,
        height: 1,
        ..area
    };
    frame.render_widget(gauge, gauge_area);
}

fn progress_label(progress: &DownloadProgress, frame_index: usize) -> String {
    if progress.stage == "Downloading" {
        match progress.total_bytes {
            Some(total) if total > 0 => {
                let percent = progress
                    .percent
                    .map(|value| value.round().clamp(0.0, 100.0) as u16)
                    .unwrap_or_else(|| {
                        ((progress.downloaded_bytes as f64 / total as f64) * 100.0)
                            .round()
                            .clamp(0.0, 100.0) as u16
                    });
                format!(
                    "[Downloading {}] {}% ({})",
                    progress.item_name,
                    percent,
                    download_summary(progress.downloaded_bytes, total, progress.speed_bps)
                )
            }
            _ => {
                let dots = ["", ".", "..", "..."][frame_index % 4];
                format!(
                    "[Downloading {}] {} downloaded{}",
                    progress.item_name,
                    format_bytes(progress.downloaded_bytes),
                    dots
                )
            }
        }
    } else {
        format!("[{} {}]", progress.stage, progress.item_name)
    }
}

fn progress_ratio(progress: &DownloadProgress, frame_index: usize) -> f64 {
    if let Some(percent) = progress.percent {
        return (percent as f64 / 100.0).clamp(0.0, 1.0);
    }
    if progress.stage == "Downloading" {
        // Unknown total: sweep a segment so the bar still reads as active.
        (frame_index % 20) as f64 / 20.0
    } else {
        1.0
    }
}

fn download_summary(downloaded: u64, total: u64, speed_bps: u64) -> String {
    const MB: u64 = 1024 * 1024;
    let size = if downloaded < MB || total < MB {
        format!("{} / {}", format_bytes(downloaded), format_bytes(total))
    } else {
        format!(
            "{:.1} / {:.1} MB",
            downloaded as f64 / MB as f64,
            total as f64 / MB as f64
        )
    };
    format!("{size} | {}", format_speed(speed_bps))
}

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < MB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    }
}

fn format_speed(bytes_per_second: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    if bytes_per_second == 0 {
        "0 B/s".to_string()
    } else if bytes_per_second < KB {
        format!("{bytes_per_second} B/s")
    } else if bytes_per_second < MB {
        format!("{:.1} KB/s", bytes_per_second as f64 / KB as f64)
    } else {
        format!("{:.1} MB/s", bytes_per_second as f64 / MB as f64)
    }
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    let status = if app.task_busy() {
        Line::from(vec![
            Span::styled("task: ", Style::default().fg(ACCENT)),
            Span::styled(
                app.task_label
                    .clone()
                    .unwrap_or_else(|| "running".to_string()),
                Style::default().fg(Color::White),
            ),
            Span::raw("  "),
            Span::styled(app.status.clone(), Style::default().fg(WARN)),
        ])
    } else if app.status.is_empty() {
        Line::from(Span::styled("ready", Style::default().fg(DIM)))
    } else {
        Line::from(Span::styled(app.status.clone(), Style::default().fg(WARN)))
    };
    frame.render_widget(
        Paragraph::new(vec![status, footer_hints(app.tab, area.width as usize)]),
        area,
    );
}

fn footer_hints(tab: Tab, width: usize) -> Line<'static> {
    let entries: &[(&str, &str)] = match tab {
        Tab::Library => &[
            ("Up/Down", "select"),
            ("Enter", "launch"),
            ("a", "add"),
            ("n", "new container"),
            ("i", "import"),
            ("m", "hub"),
            ("e", "edit"),
            ("t", "tweaks"),
            ("Del", "delete"),
            ("y", "runner"),
            ("x", "dxvk"),
            ("d/c", "driver/container"),
            ("1-5/Tab", "tabs"),
            ("q", "quit"),
        ],
        Tab::Containers => &[
            ("Up/Down", "select"),
            ("Enter", "desktop"),
            ("f", "files"),
            ("w", "winecfg"),
            ("g", "regedit"),
            ("c", "cmd"),
            ("k", "kill"),
            ("K", "kill all"),
            ("n", "new"),
            ("d/D", "driver"),
            ("r", "run .exe"),
            ("y/Y", "runner"),
            ("x/X", "dxvk"),
            ("Del", "delete"),
            ("t", "tweaks"),
            ("1-5/Tab", "tabs"),
            ("q", "quit"),
        ],
        Tab::Drivers => &[
            ("Up/Down", "select"),
            ("v", "test ICD"),
            ("1-5/Tab", "tabs"),
            ("q", "quit"),
        ],
        Tab::Hub => &[
            ("Up/Down", "select"),
            ("Enter", "versions"),
            ("v", "versions"),
            ("i", "latest"),
            ("r", "refresh"),
            ("/", "custom"),
            ("1-5/Tab", "tabs"),
            ("q", "quit"),
        ],
        Tab::Logs => &[("1-5/Tab", "tabs"), ("q", "quit")],
    };
    let visible = fitted_hint_count(entries, width, "  ");
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (index, (key, label)) in entries.iter().take(visible).enumerate() {
        if index > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(*key, Style::default().fg(ACCENT)));
        spans.push(Span::raw(format!(" {label}")));
    }
    Line::from(spans)
}

/// How many whole hints fit inside `width`, including the separators between
/// them. Entries past the returned count are omitted, never clipped.
fn fitted_hint_count(entries: &[(&str, &str)], width: usize, separator: &str) -> usize {
    let separator_width = separator.chars().count();
    let mut used = 0usize;
    let mut count = 0usize;
    for (key, label) in entries {
        let entry_width = key.chars().count() + 1 + label.chars().count();
        let total = if count == 0 {
            entry_width
        } else {
            separator_width + entry_width
        };
        if used + total > width {
            break;
        }
        used += total;
        count += 1;
    }
    count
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

fn draw_version_picker(frame: &mut Frame, area: Rect, picker: &VersionPicker) {
    let width = ((area.width as u32 * 72) / 100)
        .max(40)
        .min(area.width as u32) as u16;
    let height = ((area.height as u32 * 70) / 100)
        .max(9)
        .min(area.height as u32) as u16;
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let popup = Rect {
        x,
        y,
        width,
        height,
    };

    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(ACCENT))
        .title(Span::styled(
            format!(" Releases · {} ", picker.source.name),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if picker.loading {
        let lines = vec![
            Line::from(Span::styled(
                "Loading releases…",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "The lookup runs in the background; Esc closes.",
                Style::default().fg(DIM),
            )),
        ];
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
        return;
    }

    if let Some(error) = &picker.error {
        let lines = vec![
            Line::from(Span::styled(
                format!("error: {error}"),
                Style::default().fg(WARN).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "Esc close · i latest release",
                Style::default().fg(DIM),
            )),
        ];
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
        return;
    }

    if picker.versions.is_empty() {
        let lines = vec![
            Line::from("No releases found."),
            Line::from(""),
            Line::from(Span::styled(
                "Esc close · i latest release",
                Style::default().fg(DIM),
            )),
        ];
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
        return;
    }

    let chunks = Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).split(inner);

    let items: Vec<ListItem> = picker
        .versions
        .iter()
        .map(|version| {
            let mut title = vec![Span::styled(
                version.tag.clone(),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            )];
            if let Some(published) = version.published_at.as_deref() {
                title.push(Span::raw("  "));
                title.push(Span::styled(
                    published_label(published),
                    Style::default().fg(DIM),
                ));
            }
            ListItem::new(vec![
                Line::from(title),
                Line::from(Span::styled(
                    version_assets(picker, version),
                    Style::default().fg(DIM),
                )),
            ])
        })
        .collect();

    let list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(20, 55, 70))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");
    let mut state = ListState::default().with_selected(Some(picker.selected));
    frame.render_stateful_widget(list, chunks[0], &mut state);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "Up/Down select · Enter install exact tag · i latest · Esc close",
            Style::default().fg(DIM),
        )))
        .wrap(Wrap { trim: true }),
        chunks[1],
    );
}

fn published_label(value: &str) -> String {
    value
        .split('T')
        .next()
        .filter(|date| !date.is_empty())
        .unwrap_or(value)
        .to_string()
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

fn draw_modal(frame: &mut Frame, area: Rect, form: &Form) {
    let width = ((area.width as u32 * 64) / 100)
        .max(24)
        .min(area.width as u32) as u16;
    let height = ((area.height as u32 * 55) / 100)
        .max(7)
        .min(area.height as u32) as u16;
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let modal_area = Rect {
        x,
        y,
        width,
        height,
    };

    frame.render_widget(Clear, modal_area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(ACCENT))
        .title(Span::styled(
            format!(" {} ", form.title),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(modal_area);
    frame.render_widget(block, modal_area);

    let mut lines: Vec<Line> = Vec::new();
    for (index, field) in form.fields.iter().enumerate() {
        let active = index == form.active;
        let value_style = if active {
            Style::default()
                .bg(Color::Rgb(20, 55, 70))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let label_style = if active {
            value_style
        } else {
            Style::default().fg(DIM)
        };
        let mut value = field.value.clone();
        if active && field.choices.is_empty() {
            value.push('▌');
        }
        let mut spans = vec![
            Span::styled(format!("{:<14}", format!("{}:", field.label)), label_style),
            Span::styled(value, value_style),
        ];
        if !field.choices.is_empty() {
            let hint_style = if active {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(DIM)
            };
            spans.push(Span::styled("  [←/→]", hint_style));
        }
        lines.push(Line::from(spans));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        form.hint.clone(),
        Style::default().fg(WARN),
    )));
    if let Some(error) = &form.error {
        lines.push(Line::from(Span::styled(
            format!("error: {error}"),
            Style::default().fg(WARN).add_modifier(Modifier::BOLD),
        )));
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// Full-screen-ish editor for every Mod Menu / Engine Room knob. Only the rows
/// that fit are rendered; the window follows the active row and PageUp/PageDown.
fn draw_tweaks_editor(frame: &mut Frame, area: Rect, editor: &TweaksEditor) {
    let width = ((area.width as u32 * 74) / 100)
        .max(40)
        .min(area.width as u32) as u16;
    let height = ((area.height as u32 * 84) / 100)
        .max(10)
        .min(area.height as u32) as u16;
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let popup = Rect {
        x,
        y,
        width,
        height,
    };

    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(ACCENT))
        .title(Span::styled(
            format!(
                " {} · {}/{} ",
                editor.title,
                editor.active + 1,
                editor.fields.len()
            ),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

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
                .bg(Color::Rgb(20, 55, 70))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let label_style = if active {
            value_style
        } else {
            Style::default().fg(DIM)
        };
        let mut value = tweak.value.clone();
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
            let hint_style = if active {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(DIM)
            };
            spans.push(Span::styled("  [←/→]", hint_style));
        }
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), chunks[0]);

    let mut footer = vec![Line::from(Span::styled(
        editor.hint.clone(),
        Style::default().fg(DIM),
    ))];
    if let Some(error) = &editor.error {
        footer.push(Line::from(Span::styled(
            format!("error: {error}"),
            Style::default().fg(WARN).add_modifier(Modifier::BOLD),
        )));
    } else if let Some(tweak) = editor.fields.get(editor.active) {
        footer.push(Line::from(Span::styled(
            tweak.hint.clone(),
            Style::default().fg(DIM),
        )));
    } else {
        footer.push(Line::from(""));
    }
    frame.render_widget(
        Paragraph::new(footer).wrap(Wrap { trim: true }),
        chunks[1],
    );
}

#[cfg(test)]
mod tests {
    use super::{fitted_hint_count, shorten_driver_path, shorten_root, truncate_start};

    #[test]
    fn roots_under_home_are_shortened() {
        let home = Some("/data/data/com.termux/files/home");
        assert_eq!(
            shorten_root("/data/data/com.termux/files/home", home),
            "~"
        );
        assert_eq!(
            shorten_root("/data/data/com.termux/files/home/.local/share/tdeck", home),
            "~/.local/share/tdeck"
        );
        assert_eq!(shorten_root("/sdcard/tdeck", home), "/sdcard/tdeck");
        assert_eq!(shorten_root("/home/other", Some("")), "/home/other");
        assert_eq!(shorten_root("/home/other", None), "/home/other");
    }

    #[test]
    fn hints_are_omitted_whole_when_width_runs_out() {
        let entries = [("Enter", "desktop"), ("f", "files"), ("k", "kill")];
        assert_eq!(fitted_hint_count(&entries, 0, "  "), 0);
        assert_eq!(fitted_hint_count(&entries, 13, "  "), 1);
        assert_eq!(fitted_hint_count(&entries, 15, "  "), 1);
        assert_eq!(fitted_hint_count(&entries, 22, "  "), 2);
        assert_eq!(fitted_hint_count(&entries, 100, "  "), 3);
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
    fn driver_paths_under_home_are_shortened() {
        assert_eq!(
            shorten_driver_path(
                "/data/data/com.termux/files/home/.local/share/termux-deck/drivers/turnip",
                Some("/data/data/com.termux/files/home")
            ),
            "~/.local/share/termux-deck/drivers/turnip"
        );
        assert_eq!(
            shorten_driver_path("/opt/drivers/turnip", Some("/data/data/com.termux/files/home")),
            "/opt/drivers/turnip"
        );
        assert_eq!(
            shorten_driver_path("/opt/drivers/turnip", None),
            "/opt/drivers/turnip"
        );
    }

    #[test]
    fn system_runner_paths_under_home_are_shortened() {
        assert_eq!(
            shorten_root(
                "/data/data/com.termux/files/home/.local/share/termux-deck/runners/system-wine/bin/wine",
                Some("/data/data/com.termux/files/home")
            ),
            "~/.local/share/termux-deck/runners/system-wine/bin/wine"
        );
    }
}
