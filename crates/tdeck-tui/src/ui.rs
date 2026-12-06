//! Rendering of the terminal launcher.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap,
};
use ratatui::Frame;

use crate::app::{App, Form, Tab};

const ACCENT: Color = Color::Cyan;
const WARN: Color = Color::Yellow;
const DIM: Color = Color::DarkGray;

const LOGO: [&str; 3] = [
    "╔╦╗╔═╗╦═╗╔╦╗╦ ╦═╗ ╔╦╗╔═╗╔═╗╦╔═",
    " ║ ║╣ ╠╦╝ ║ ║ ║ ║  ║║║║╣ ║  ╠╩╗",
    " ╩ ╚═╝╩╚═ ╩ ╚═╝╩═╝ ═╩╝╚═╝╚═╝╩ ╩",
];

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let rows = Layout::vertical([
        Constraint::Length(4),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(2),
    ])
    .split(area);

    draw_header(frame, rows[0], app);
    draw_tabs(frame, rows[1], app);
    match app.tab {
        Tab::Library => draw_library(frame, rows[2], app),
        Tab::Logs => draw_logs(frame, rows[2], app),
    }
    draw_footer(frame, rows[3], app);

    if let Some(form) = &app.modal {
        draw_modal(frame, area, form);
    }
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let columns = Layout::horizontal([Constraint::Length(38), Constraint::Min(0)]).split(area);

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
            Span::styled(
                app.session.mode.label(),
                Style::default().fg(ACCENT),
            ),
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
            Span::raw(app.paths.root().display().to_string()),
        ]),
    ];
    frame.render_widget(Paragraph::new(summary), columns[1]);
}

fn draw_tabs(frame: &mut Frame, area: Rect, app: &App) {
    let selected = match app.tab {
        Tab::Library => 0,
        Tab::Logs => 1,
    };
    let tabs = Tabs::new(vec![Tab::Library.title(), Tab::Logs.title()])
        .select(selected)
        .style(Style::default().fg(DIM))
        .highlight_style(
            Style::default()
                .fg(ACCENT)
                .add_modifier(Modifier::BOLD),
        )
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
        Line::from(Span::styled(
            game.id.clone(),
            Style::default().fg(DIM),
        )),
        Line::from(""),
        field("Executable", &game.executable),
    ];
    if let Some(description) = &game.description {
        lines.push(field("About", description));
    }
    lines.push(field(
        "Container",
        &match container {
            Some(c) => format!(
                "{} ({}, {} games)",
                c.name,
                c.arch.as_str(),
                c.game_count
            ),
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
    lines.push(field(
        "DXVK",
        game.dxvk.as_deref().unwrap_or("not managed"),
    ));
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
        "Enter launches · d cycles driver · c cycles container · Tab switches to Logs",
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

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    let status = if app.task_busy {
        Line::from(vec![
            Span::styled("task: ", Style::default().fg(ACCENT)),
            Span::styled(
                app.task_label.clone().unwrap_or_else(|| "running".to_string()),
                Style::default().fg(Color::White),
            ),
            Span::raw("  "),
            Span::styled(app.status.clone(), Style::default().fg(WARN)),
        ])
    } else if app.status.is_empty() {
        Line::from(Span::styled("ready", Style::default().fg(DIM)))
    } else {
        Line::from(Span::styled(
            app.status.clone(),
            Style::default().fg(WARN),
        ))
    };
    let keys = Line::from(vec![
        Span::styled("↑↓", Style::default().fg(ACCENT)),
        Span::raw(" select  "),
        Span::styled("a", Style::default().fg(ACCENT)),
        Span::raw(" add  "),
        Span::styled("n", Style::default().fg(ACCENT)),
        Span::raw(" container  "),
        Span::styled("i", Style::default().fg(ACCENT)),
        Span::raw(" import  "),
        Span::styled("m", Style::default().fg(ACCENT)),
        Span::raw(" hub  "),
        Span::styled("e", Style::default().fg(ACCENT)),
        Span::raw(" edit  "),
        Span::styled("d/c", Style::default().fg(ACCENT)),
        Span::raw(" driver/container  "),
        Span::styled("Tab", Style::default().fg(ACCENT)),
        Span::raw(" logs  "),
        Span::styled("Enter", Style::default().fg(ACCENT)),
        Span::raw(" launch  "),
        Span::styled("q", Style::default().fg(ACCENT)),
        Span::raw(" quit"),
    ]);
    frame.render_widget(Paragraph::new(vec![status, keys]), area);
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
            Style::default()
                .fg(ACCENT)
                .add_modifier(Modifier::BOLD),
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
        if active {
            value.push('▌');
        }
        lines.push(Line::from(vec![
            Span::styled(format!("{:<14}", format!("{}:", field.label)), label_style),
            Span::styled(value, value_style),
        ]));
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

    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false }),
        inner,
    );
}
