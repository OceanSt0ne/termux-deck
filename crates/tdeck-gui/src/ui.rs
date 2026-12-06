//! imgui widget tree for TermuxDeck.

use imgui::{Condition, Ui, WindowFlags};

use crate::state::GuiState;

const ACCENT: [f32; 4] = [0.34, 0.86, 1.0, 1.0];
const DIM: [f32; 4] = [0.55, 0.60, 0.66, 1.0];
const WARN: [f32; 4] = [1.0, 0.76, 0.32, 1.0];
const TEXT: [f32; 4] = [0.90, 0.93, 0.96, 1.0];

pub fn draw(ui: &Ui, state: &mut GuiState) {
    let [width, height] = ui.io().display_size;
    ui.window("TermuxDeck")
        .position([0.0, 0.0], Condition::Always)
        .size([width, height], Condition::Always)
        .title_bar(false)
        .resizable(false)
        .movable(false)
        .flags(WindowFlags::NO_SAVED_SETTINGS)
        .build(|| {
            draw_header(ui, state);
            ui.separator();
            let available = ui.content_region_avail();
            let body_height = (available[1] - 4.0).max(80.0);
            let left_width = (available[0] * 0.32).clamp(170.0, 360.0);

            ui.child_window("##library")
                .size([left_width, body_height])
                .border(true)
                .build(|| draw_library(ui, state));
            ui.same_line();
            ui.child_window("##details")
                .size([0.0, body_height])
                .border(true)
                .build(|| draw_details(ui, state));
        });
}

fn draw_header(ui: &Ui, state: &GuiState) {
    ui.text_colored(ACCENT, "TERMUXDECK");
    ui.same_line();
    ui.text_disabled(format!(
        " native game launcher  ·  session {}  ·  {} games  ·  {} drivers",
        state.session.mode.label(),
        state.games.len(),
        state.drivers.len()
    ));
}

fn draw_library(ui: &Ui, state: &mut GuiState) {
    ui.text_colored(DIM, "LIBRARY");
    ui.separator();
    if state.games.is_empty() {
        ui.text_disabled("No game profiles yet.");
        ui.text_wrapped(format!(
            "Put <id>.toml into {}",
            state.paths.games_dir().display()
        ));
        return;
    }

    for index in 0..state.games.len() {
        let (title, driver, container) = {
            let game = &state.games[index];
            (
                game.title.clone(),
                game.driver.clone(),
                game.container.clone(),
            )
        };
        let selected = index == state.selected;
        let label = format!("{} {}", if selected { "▶" } else { " " }, title);
        if ui
            .selectable_config(&label)
            .selected(selected)
            .build()
        {
            state.selected = index;
        }
        ui.text_disabled(format!("    {driver} · {container}"));
    }
}

fn draw_details(ui: &Ui, state: &GuiState) {
    let Some(game) = state.selected_game() else {
        ui.text_disabled("Select a game.");
        return;
    };

    ui.text_colored(TEXT, &game.title);
    ui.text_disabled(&game.id);
    ui.separator();

    field(ui, "Executable", &game.executable);
    if let Some(description) = &game.description {
        field(ui, "About", description);
    }

    let container = state
        .containers
        .iter()
        .find(|c| c.name == game.container);
    field(
        ui,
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
    );

    let driver = state.drivers.iter().find(|d| d.name == game.driver);
    let driver_text = match driver {
        Some(d) => format!("{} ({})", d.name, d.kind.as_str()),
        None => format!("{} (missing)", game.driver),
    };
    ui.text_colored(
        if driver.is_some() { TEXT } else { WARN },
        format!("{:<12}{driver_text}", "Driver"),
    );

    field(ui, "DXVK", game.dxvk.as_deref().unwrap_or("not managed"));
    field(ui, "Runner", &game.runner);
    field(ui, "Resolution", &game.resolution);
    field(ui, "Wine arch", game.arch.as_str());

    if !game.env.is_empty() {
        ui.separator();
        ui.text_colored(ACCENT, "Environment");
        for (key, value) in &game.env {
            ui.text_colored(DIM, format!("  {key}="));
            ui.same_line();
            ui.text_colored(TEXT, value);
        }
    }

    ui.separator();
    draw_log(ui, state);
}

fn draw_log(ui: &Ui, state: &GuiState) {
    ui.text_colored(ACCENT, "LOG");
    ui.child_window("##log")
        .size([0.0, 120.0])
        .border(true)
        .build(|| {
            let start = state.log.len().saturating_sub(40);
            for line in &state.log[start..] {
                if line.starts_with("[stderr]") {
                    ui.text_colored(WARN, line);
                } else {
                    ui.text_disabled(line);
                }
            }
        });
}

fn field(ui: &Ui, label: &str, value: &str) {
    ui.text_colored(DIM, format!("{label:<12}"));
    ui.same_line();
    ui.text_wrapped(value);
}
