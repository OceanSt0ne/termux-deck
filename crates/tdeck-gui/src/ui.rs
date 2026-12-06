//! imgui widget tree for TermuxDeck.

use imgui::{Condition, Key, Ui, WindowFlags};

use crate::state::GuiState;

const ACCENT: [f32; 4] = [0.34, 0.86, 1.0, 1.0];
const DIM: [f32; 4] = [0.55, 0.60, 0.66, 1.0];
const WARN: [f32; 4] = [1.0, 0.76, 0.32, 1.0];
const GOOD: [f32; 4] = [0.45, 0.90, 0.55, 1.0];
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
            let log_height = (available[1] * 0.24).clamp(90.0, 180.0);
            let body_height = (available[1] - log_height - 18.0).max(120.0);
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

            ui.spacing();
            ui.child_window("##log")
                .size([0.0, log_height])
                .border(true)
                .build(|| draw_log(ui, state));

            ui.separator();
            let color = if state.launching {
                WARN
            } else if state.status.contains("failed") {
                WARN
            } else {
                DIM
            };
            ui.text_colored(color, &state.status);
            ui.same_line();
            ui.text_disabled("· F5 launch · click a game to select");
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
        if ui.selectable_config(&label).selected(selected).build() {
            state.selected = index;
        }
        if ui.is_item_hovered() {
            ui.tooltip_text(format!("{driver} · {container}"));
        }
        ui.text_disabled(format!("    {driver} · {container}"));
    }
}

fn draw_details(ui: &Ui, state: &mut GuiState) {
    let Some(mut game) = state.selected_game().cloned() else {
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

    // Driver selector.
    ui.text_colored(DIM, format!("{:<12}", "Driver"));
    ui.same_line();
    let driver_names: Vec<String> = state.drivers.iter().map(|d| d.name.clone()).collect();
    if driver_names.is_empty() {
        ui.text_disabled(format!("{} (no drivers imported)", game.driver));
    } else {
        let mut current = driver_names
            .iter()
            .position(|n| n == &game.driver)
            .unwrap_or(0);
        ui.set_next_item_width(240.0);
        if ui.combo_simple_string("##driver", &mut current, &driver_names) {
            let chosen = driver_names[current].clone();
            state.set_driver(&chosen);
            game.driver = chosen;
        }
    }

    // Container selector.
    ui.text_colored(DIM, format!("{:<12}", "Container"));
    ui.same_line();
    let container_names: Vec<String> = state
        .containers
        .iter()
        .map(|c| c.name.clone())
        .collect();
    if container_names.is_empty() {
        ui.text_disabled(format!("{} (no containers yet)", game.container));
    } else {
        let mut current = container_names
            .iter()
            .position(|n| n == &game.container)
            .unwrap_or(0);
        ui.set_next_item_width(240.0);
        if ui.combo_simple_string("##container", &mut current, &container_names) {
            let chosen = container_names[current].clone();
            state.set_container(&chosen);
            game.container = chosen;
        }
    }

    // DXVK selector (none + imported releases).
    ui.text_colored(DIM, format!("{:<12}", "DXVK"));
    ui.same_line();
    let mut dxvk_options = vec!["none".to_string()];
    dxvk_options.extend(state.dxvk_profiles.iter().map(|d| d.name.clone()));
    let current_dxvk = game
        .dxvk
        .as_ref()
        .and_then(|name| dxvk_options.iter().position(|n| n == name))
        .unwrap_or(0);
    let mut selected_dxvk = current_dxvk;
    ui.set_next_item_width(240.0);
    if ui.combo_simple_string("##dxvk", &mut selected_dxvk, &dxvk_options) {
        let chosen = if selected_dxvk == 0 {
            None
        } else {
            Some(dxvk_options[selected_dxvk].as_str())
        };
        state.set_dxvk(chosen);
        game.dxvk = chosen.map(str::to_string);
    }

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
    if state.launching {
        ui.text_colored(WARN, "game is running…");
        ui.same_line();
        ui.text_disabled("output streams into the log below");
    } else if ui.button_with_size("Launch", [140.0, 30.0])
        || ui.is_key_pressed(Key::F5)
    {
        state.request_launch();
    }
    ui.same_line();
    ui.text_colored(GOOD, game.dxvk.as_deref().unwrap_or("no dxvk"));
}

fn draw_log(ui: &Ui, state: &GuiState) {
    ui.text_colored(ACCENT, "LAUNCH LOG");
    ui.separator();
    let sticky = (ui.scroll_y() - ui.scroll_max_y()).abs() < 2.0;
    let start = state.log.len().saturating_sub(400);
    for line in &state.log[start..] {
        if line.starts_with("[stderr]") {
            ui.text_colored(WARN, line);
        } else if line.starts_with("launch failed") {
            ui.text_colored([1.0, 0.45, 0.40, 1.0], line);
        } else if line.starts_with("── ") {
            ui.text_colored(ACCENT, line);
        } else {
            ui.text_disabled(line);
        }
    }
    if sticky {
        ui.set_scroll_here_y_with_ratio(1.0);
    }
}

fn field(ui: &Ui, label: &str, value: &str) {
    ui.text_colored(DIM, format!("{label:<12}"));
    ui.same_line();
    ui.text_wrapped(value);
}
