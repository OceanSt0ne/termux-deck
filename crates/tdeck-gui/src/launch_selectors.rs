//! Shared launch-default selectors for the Hangar and Flight Deck windows.
//!
//! Every edit only touches [`GuiState::launch_options`], so unsaved choices
//! survive window toggles, refreshes and opening/closing the Remote Hub modal.

use imgui::Ui;

use crate::state::GuiState;
use crate::theme;
use tdeck_core::tweaks::RESOLUTIONS;
use tdeck_core::X11Backend;

/// Draw the runner, driver, DXVK, resolution and X11 combos.
pub fn draw(ui: &Ui, state: &mut GuiState, heading: &str) {
    theme::section(ui, heading);

    // Runner: the label shows the installed version and architecture, while
    // the launch option keeps the raw directory name.
    let runner_choices = state.runner_choices();
    let runner_labels: Vec<String> = runner_choices
        .iter()
        .map(|(label, _)| label.clone())
        .collect();
    let runner_values: Vec<String> = runner_choices
        .iter()
        .map(|(_, value)| value.clone())
        .collect();
    let current_runner = state.launch_options.runner.as_deref().unwrap_or("system");
    let mut runner_index = runner_values
        .iter()
        .position(|value| value.as_str() == current_runner)
        .unwrap_or(0);
    ui.text_disabled("Runner");
    ui.same_line();
    ui.set_next_item_width(220.0);
    if ui.combo_simple_string("##launch-runner", &mut runner_index, &runner_labels) {
        if let Some(value) = runner_values.get(runner_index) {
            state.launch_options.runner = Some(value.clone());
        }
    }

    // Driver: full installed directory names (e.g. purple-turnip-v26.1.0).
    let driver_names = state.driver_choices();
    let current_driver = state.launch_options.driver.as_deref().unwrap_or("system");
    let mut driver_index = driver_names
        .iter()
        .position(|name| name.as_str() == current_driver)
        .unwrap_or(0);
    ui.text_disabled("Driver");
    ui.same_line();
    ui.set_next_item_width(220.0);
    if ui.combo_simple_string("##launch-driver", &mut driver_index, &driver_names) {
        if let Some(name) = driver_names.get(driver_index) {
            state.launch_options.driver = Some(name.clone());
        }
    }

    let dxvk_names = state.dxvk_choices();
    let current_dxvk = state.launch_options.dxvk.as_deref().unwrap_or("none");
    let mut dxvk_index = dxvk_names
        .iter()
        .position(|name| name.as_str() == current_dxvk)
        .unwrap_or(0);
    ui.text_disabled("DXVK");
    ui.same_line();
    ui.set_next_item_width(220.0);
    if ui.combo_simple_string("##launch-dxvk", &mut dxvk_index, &dxvk_names) {
        if let Some(name) = dxvk_names.get(dxvk_index) {
            state.launch_options.dxvk = Some(name.clone());
        }
    }

    let current_resolution = state
        .launch_options
        .resolution
        .as_deref()
        .unwrap_or("1280x720");
    let mut resolution_index = RESOLUTIONS
        .iter()
        .position(|resolution| *resolution == current_resolution)
        .unwrap_or(2);
    if resolution_index >= RESOLUTIONS.len() {
        resolution_index = 0;
    }
    ui.text_disabled("Resolution");
    ui.same_line();
    ui.set_next_item_width(220.0);
    if ui.combo_simple_string("##launch-resolution", &mut resolution_index, RESOLUTIONS) {
        if let Some(name) = RESOLUTIONS.get(resolution_index) {
            state.launch_options.resolution = Some((*name).to_string());
        }
    }

    let x11_labels = ["Auto", "termux-x11-extra", "termux-x11"];
    let current_x11 = state.launch_options.x11_backend.unwrap_or(X11Backend::Auto);
    let mut x11_index = X11Backend::ALL
        .iter()
        .position(|backend| *backend == current_x11)
        .unwrap_or(0);
    if x11_index >= x11_labels.len() {
        x11_index = 0;
    }
    ui.text_disabled("X11 Client");
    ui.same_line();
    ui.set_next_item_width(220.0);
    if ui.combo_simple_string("##launch-x11-backend", &mut x11_index, &x11_labels) {
        if let Some(backend) = X11Backend::ALL.get(x11_index) {
            state.launch_options.x11_backend = Some(*backend);
        }
    }
}
