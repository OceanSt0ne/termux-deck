//! Flight Deck library and quick-launch window.

use imgui::{Condition, StyleColor, Ui, WindowFlags};

use crate::launch_selectors;
use crate::state::{FormKind, GuiState};
use crate::theme;
use tdeck_core::PerfPreset;

const ACCENT: [f32; 4] = [0.34, 0.86, 1.0, 1.0];
const DIM: [f32; 4] = [0.55, 0.60, 0.66, 1.0];
const TEXT: [f32; 4] = [0.90, 0.93, 0.96, 1.0];

/// Draw the movable library window.
pub fn draw(ui: &Ui, state: &mut GuiState) {
    ui.window("Quick Test & Games")
        .position([16.0, 70.0], Condition::FirstUseEver)
        .size([600.0, 590.0], Condition::FirstUseEver)
        .flags(WindowFlags::NO_SAVED_SETTINGS)
        .build(|| {
            draw_header(ui, state);
            draw_quick_test(ui, state);
            draw_search(ui, state);
            draw_details(ui, state);
            launch_selectors::draw(ui, state, "LAUNCH OPTIONS");
            draw_performance(ui, state);
            draw_actions(ui, state);
            draw_status(ui, state);
        });
}

/// Out-of-library executable runner with an optional DXVK benchmark HUD.
fn draw_quick_test(ui: &Ui, state: &mut GuiState) {
    theme::section(ui, "QUICK TEST");
    ui.set_next_item_width(-1.0);
    ui.input_text("##ad-hoc-exe", &mut state.ad_hoc_exe)
        .hint("/sdcard/Download/game.exe")
        .build();

    let container = state
        .selected_container_info()
        .map(|container| container.name.clone());
    {
        let _disabled = ui.begin_disabled(state.task_busy() || state.launching);
        if ui.button_with_size("Run .exe", [120.0, 26.0]) {
            state.run_ad_hoc_exe();
        }
    }
    ui.same_line();
    match container.as_deref() {
        Some(name) => ui.text_disabled(format!("in container '{name}'")),
        None => ui.text_colored(theme::WARN, "no container selected"),
    }

    ui.checkbox(
        "Benchmark HUD (DXVK_HUD=fps,gpuload,devinfo)",
        &mut state.benchmark_hud,
    );
    if !state.ad_hoc_status.is_empty() {
        ui.text_colored(theme::MUTED, &state.ad_hoc_status);
    }
    ui.separator();
}

/// Heading plus the always-visible create, import and hub actions.
fn draw_header(ui: &Ui, state: &mut GuiState) {
    theme::heading(ui, "Flight Deck - Games Library");
    if ui.button("+ Add Game") {
        state.open_modal(FormKind::AddGame);
    }
    ui.same_line();
    if ui.button("Import / Scan") {
        state.open_modal(FormKind::Import);
    }
    ui.same_line();
    if ui.button("Remote Hub") {
        state.open_modal(FormKind::Hub);
    }
    ui.separator();
}

fn draw_search(ui: &Ui, state: &mut GuiState) {
    theme::section(ui, "GAMES");
    ui.set_next_item_width(-1.0);
    ui.input_text("##search", &mut state.search)
        .hint("Search games...")
        .build();

    let matches = state.filtered_games();
    if matches.is_empty() {
        if state.games.is_empty() {
            ui.text_disabled("No games yet - use + Add Game or Import / Scan.");
        } else {
            ui.text_disabled("No games match this search.");
        }
        return;
    }

    ui.child_window("##library-games")
        .size([0.0, 160.0])
        .border(true)
        .build(|| {
            for idx in matches {
                let Some((title, id, container, driver)) = state.games.get(idx).map(|game| {
                    (
                        game.title.clone(),
                        game.id.clone(),
                        game.container.clone(),
                        game.driver.clone(),
                    )
                }) else {
                    continue;
                };
                if ui
                    .selectable_config(format!("{}##{}", title, idx))
                    .selected(idx == state.selected)
                    .build()
                {
                    state.select_game(idx);
                }
                if ui.is_item_hovered() {
                    ui.tooltip_text(format!("{id} | {container} | {driver}"));
                }
                // Compact badge so each row shows where the game lives.
                ui.same_line();
                theme::chip(ui, &container, true, ACCENT);
                ui.same_line();
                theme::chip(ui, &driver, true, DIM);
            }
        });
}

fn draw_details(ui: &Ui, state: &mut GuiState) {
    theme::section(ui, "DETAILS");
    let Some(game) = state.selected_game().cloned() else {
        ui.text_disabled("No game selected");
        return;
    };

    ui.text_colored(TEXT, &game.title);
    field(ui, "Executable", &game.executable);
    field(ui, "Container", &game.container);
    field(ui, "Driver", &game.driver);
    field(ui, "DXVK", game.dxvk.as_deref().unwrap_or("-"));
    field(ui, "Runner", &game.runner);
    field(ui, "Resolution", &game.resolution);
    field(ui, "Perf preset", state.tweaks.perf_preset.label());
}

fn draw_performance(ui: &Ui, state: &mut GuiState) {
    theme::section(ui, "PERFORMANCE");
    let presets = [
        PerfPreset::Battery,
        PerfPreset::Balanced,
        PerfPreset::Overdrive,
        PerfPreset::MoboxExtreme,
        PerfPreset::UnityFix,
        PerfPreset::Custom,
    ];
    let labels = presets.map(PerfPreset::label);
    let mut current = presets
        .iter()
        .position(|preset| *preset == state.tweaks.perf_preset)
        .unwrap_or(1);

    ui.set_next_item_width(220.0);
    if ui.combo_simple_string("##perf-preset", &mut current, &labels) {
        state.apply_perf_preset(presets[current]);
    }
    ui.same_line();
    ui.text_disabled("writes to the selected profile");
}

fn draw_actions(ui: &Ui, state: &mut GuiState) {
    let has_game = state.selected_game().is_some();
    let pending_game = state.pending_game_delete.as_deref().and_then(|pending| {
        state
            .games
            .get(state.selected)
            .filter(|game| game.id.as_str() == pending)
            .map(|game| game.title.clone())
    });
    ui.separator();

    {
        let _launch_disabled = ui.begin_disabled(state.launching || !has_game);
        let _accent = ui.push_style_color(StyleColor::Button, ACCENT);
        if ui.button_with_size("Launch", [140.0, 32.0]) {
            state.request_launch();
        }
    }

    ui.same_line();
    {
        let _edit_disabled = ui.begin_disabled(!has_game);
        if ui.button("Edit") {
            state.open_modal(FormKind::EditGame);
        }
    }
    ui.same_line();
    {
        let _delete_disabled = ui.begin_disabled(!has_game);
        if let Some(title) = pending_game.as_deref() {
            let label = format!("Confirm Delete Game '{title}'");
            let _danger = ui.push_style_color(StyleColor::Button, theme::DANGER);
            if ui.button_with_size(&label, [240.0, 32.0]) {
                state.confirm_delete_selected_game();
            }
            ui.same_line();
            if ui.button("Cancel") {
                state.cancel_delete_selected_game();
            }
        } else if ui.button("Delete") {
            state.request_delete_selected_game();
        }
    }
    ui.same_line();
    ui.text_disabled("F5 - Launch (global)");
}

fn draw_status(ui: &Ui, state: &GuiState) {
    ui.separator();
    if state.task_busy() {
        let label = if state.task_label.trim().is_empty() {
            "background task"
        } else {
            state.task_label.as_str()
        };
        ui.text_colored(ACCENT, format!("busy | {label}"));
        ui.same_line();
    } else if state.launching {
        ui.text_colored(theme::OK, "launching");
        ui.same_line();
    }

    if state.task_busy() || state.launching {
        ui.text_colored(ACCENT, &state.status);
    } else {
        ui.text_disabled(&state.status);
    }

    if !state.errors.is_empty() {
        ui.text_colored(
            theme::WARN,
            format!("{} profile error(s)", state.errors.len()),
        );
    }
}

fn field(ui: &Ui, label: &str, value: &str) {
    ui.text_colored(DIM, format!("{label:<12}"));
    ui.same_line();
    ui.text(value);
}
