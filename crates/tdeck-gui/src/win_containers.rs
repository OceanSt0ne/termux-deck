//! Hangar window: containers list, launch defaults, drive maps and overrides.

use imgui::{Condition, Key, StyleColor, Ui, WindowFlags};

use crate::launch_selectors;
use crate::state::{FormKind, GuiState};
use crate::theme;
use tdeck_core::tweaks::{ENGINE_PRESETS, WINDOWS_VERSIONS};
use tdeck_core::{ContainerDefaults, ContainerTool, PerfPreset};

pub fn draw(ui: &Ui, state: &mut GuiState) {
    if ui.is_key_pressed(Key::Escape) {
        state.delete_confirm = None;
        state.pending_game_delete = None;
    }
    ui.window("Hangar - Containers & Overrides")
        .position([16.0, 70.0], Condition::FirstUseEver)
        .size([820.0, 560.0], Condition::FirstUseEver)
        .flags(WindowFlags::NO_SAVED_SETTINGS)
        .build(|| {
            draw_containers(ui, state);
            ui.separator();
            draw_actions(ui, state);
            ui.separator();
            draw_defaults(ui, state);
            ui.separator();
            draw_windows(ui, state);
            ui.separator();
            draw_drive_maps(ui, state);
            ui.separator();
            draw_dll_overrides(ui, state);
            ui.separator();
            draw_env(ui, state);
            ui.separator();

            // One wrapped footer: the status used to sit in two clipped places.
            let status_color = if state.task_failed {
                theme::DANGER
            } else if state.task_busy() {
                theme::WARN
            } else {
                theme::MUTED
            };
            let _status = ui.push_style_color(StyleColor::Text, status_color);
            ui.text_wrapped(&state.status);
        });
}

fn draw_containers(ui: &Ui, state: &mut GuiState) {
    theme::heading(ui, "CONTAINERS");

    ui.set_next_item_width(-1.0);
    ui.input_text("##container-search", &mut state.container_search)
        .hint("Search containers...")
        .build();

    if ui.button("+ New Container") {
        state.open_modal(FormKind::NewContainer);
    }
    ui.same_line();
    ui.set_next_item_width(180.0);
    ui.input_text("##clone-target", &mut state.clone_target)
        .hint("clone target")
        .build();
    ui.same_line();
    if ui.button("Clone") {
        let target = state.clone_target.clone();
        state.clone_selected_container(&target);
    }
    ui.same_line();
    let delete_blocked = state.selected_container_info().is_none();
    {
        let _disabled = ui.begin_disabled(delete_blocked);
        if ui.button("Delete") {
            state.request_delete_selected_container();
        }
    }

    let matches = state.filtered_containers();
    ui.child_window("##container-list")
        .size([0.0, 180.0])
        .border(true)
        .build(|| {
            if matches.is_empty() {
                ui.text_disabled("No containers match");
                return;
            }

            for index in matches {
                let selected = index == state.selected_container;
                let Some(container) = state.containers.get(index) else {
                    continue;
                };
                let name = container.name.clone();
                let arch = container.arch.as_str();
                let game_count = container.game_count;
                let version = container
                    .windows_version
                    .clone()
                    .unwrap_or_else(|| "default".to_string());
                let driver = container
                    .default_driver
                    .clone()
                    .unwrap_or_else(|| "system".to_string());
                let dxvk = container
                    .default_dxvk
                    .clone()
                    .unwrap_or_else(|| "off".to_string());
                let resolution = container
                    .default_resolution
                    .clone()
                    .unwrap_or_else(|| "1280x720".to_string());
                let status = state.container_status(index);
                let (status_label, status_color) = if status.running {
                    (format!("RUNNING | {} proc", status.processes), theme::OK)
                } else {
                    ("stopped".to_string(), theme::MUTED)
                };

                let label = format!(
                    "{} {name} | {arch} | {game_count} games | {version}##container{index}",
                    if selected { ">" } else { " " }
                );
                if ui.selectable_config(&label).selected(selected).build() {
                    state.select_container(index);
                }
                ui.text_colored(status_color, &status_label);
                ui.same_line();
                ui.text_colored(
                    theme::MUTED,
                    format!("driver {driver} | dxvk {dxvk} | {resolution}"),
                );
            }
        });
}

fn draw_actions(ui: &Ui, state: &mut GuiState) {
    let selected_name = state
        .selected_container_info()
        .map(|container| container.name.clone());
    let has_selected = selected_name.is_some();
    let pending = matches!(
        (&state.delete_confirm, &selected_name),
        (Some(pending), Some(selected)) if pending == selected
    );
    {
        let _disabled = ui.begin_disabled(!has_selected);
        if ui.button_with_size("Launch Desktop", [150.0, 30.0]) {
            state.launch_selected_container_desktop();
        }
        ui.same_line();
        if ui.button_with_size("File Manager", [120.0, 30.0]) {
            state.launch_selected_container_tool(ContainerTool::FileManager);
        }
        ui.same_line();
        if ui.button_with_size("WineCfg", [100.0, 30.0]) {
            state.launch_selected_container_tool(ContainerTool::WineCfg);
        }
        ui.same_line();
        if ui.button_with_size("Regedit", [100.0, 30.0]) {
            state.launch_selected_container_tool(ContainerTool::Regedit);
        }
        ui.same_line();
        if ui.button_with_size("Cmd", [80.0, 30.0]) {
            state.launch_selected_container_tool(ContainerTool::Cmd);
        }
        ui.same_line();
        {
            let _danger = ui.push_style_color(StyleColor::Button, theme::DANGER);
            if ui.button_with_size("Kill Prefix", [120.0, 30.0]) {
                state.kill_selected_container();
            }
        }
        ui.same_line();
        {
            let _danger = ui.push_style_color(StyleColor::Button, theme::DANGER);
            if ui.button_with_size("Delete Container", [170.0, 30.0]) {
                state.request_delete_selected_container();
            }
        }
    }
    if pending {
        let label = format!(
            "Confirm Delete '{}'",
            selected_name.as_deref().unwrap_or_default()
        );
        {
            let _danger = ui.push_style_color(StyleColor::Button, theme::DANGER);
            if ui.button_with_size(&label, [240.0, 30.0]) {
                state.confirm_delete_selected_container();
            }
        }
        ui.same_line();
        if ui.button_with_size("Cancel", [100.0, 30.0]) {
            state.cancel_delete_selected_container();
        }
    }
    // Status lives in the wrapped footer at the bottom of the window; only the
    // short task label stays next to the action buttons.
    if state.task_busy() && !state.task_label.is_empty() {
        ui.text_disabled(&state.task_label);
    }
}

fn draw_defaults(ui: &Ui, state: &mut GuiState) {
    if state.selected_container_info().is_none() {
        theme::section(ui, "LAUNCH DEFAULTS");
        ui.text_disabled("Select a container to edit its launch defaults.");
        return;
    }

    launch_selectors::draw(ui, state, "LAUNCH DEFAULTS");

    let defaults: ContainerDefaults = state.selected_container_defaults().unwrap_or_default();
    let preset_labels: Vec<&str> = ENGINE_PRESETS
        .iter()
        .map(|preset| preset.engine_label())
        .collect();
    let current_preset = defaults.perf_preset.unwrap_or(PerfPreset::Balanced);
    let mut preset_index = ENGINE_PRESETS
        .iter()
        .position(|preset| *preset == current_preset)
        .unwrap_or(1);
    if preset_index >= ENGINE_PRESETS.len() {
        preset_index = 0;
    }
    ui.text_disabled("Perf preset");
    ui.same_line();
    ui.set_next_item_width(220.0);
    ui.combo_simple_string("##default-preset", &mut preset_index, &preset_labels);

    if ui.button("Save Defaults") {
        let driver = state
            .launch_options
            .driver
            .clone()
            .filter(|name| !name.eq_ignore_ascii_case("system"));
        let dxvk =
            state.launch_options.dxvk.clone().filter(|name| {
                !name.eq_ignore_ascii_case("none") && !name.eq_ignore_ascii_case("off")
            });
        let resolution = state.launch_options.resolution.clone();
        let preset = ENGINE_PRESETS.get(preset_index).copied();
        let runner = state.launch_options.runner.clone();
        let x11_backend = state.launch_options.x11_backend;
        state.save_container_defaults(driver, dxvk, resolution, preset, runner, x11_backend);
    }
}

fn draw_windows(ui: &Ui, state: &mut GuiState) {
    theme::section(ui, "WINDOWS VERSION & SERVICES");
    let Some(container) = state.containers.get(state.selected_container).cloned() else {
        ui.text_disabled("Select a container first.");
        return;
    };

    let current = container
        .windows_version
        .as_deref()
        .and_then(|version| {
            WINDOWS_VERSIONS
                .iter()
                .position(|candidate| *candidate == version)
        })
        .unwrap_or(0);
    let mut version_index = current;
    if version_index >= WINDOWS_VERSIONS.len() {
        version_index = 0;
    }
    ui.text_disabled("Windows version");
    ui.same_line();
    if ui.combo_simple_string("##windows-version", &mut version_index, WINDOWS_VERSIONS) {
        if let Some(version) = WINDOWS_VERSIONS.get(version_index) {
            state.set_container_windows_version(&container.name, *version);
        }
    }

    let services = ["Full", "Essential"];
    let mut services_index = if container.services_mode.as_deref() == Some("essential") {
        1
    } else {
        0
    };
    if services_index >= services.len() {
        services_index = 0;
    }
    ui.text_disabled("Services");
    ui.same_line();
    if ui.combo_simple_string("##services", &mut services_index, &services) {
        state.set_container_services(&container.name, services_index == 1);
    }
}

fn draw_drive_maps(ui: &Ui, state: &mut GuiState) {
    theme::section(ui, "DRIVE MAPS");
    let Some(container) = state.containers.get(state.selected_container).cloned() else {
        ui.text_disabled("Select a container first.");
        return;
    };

    let drive_maps = container.drive_maps.clone();
    if drive_maps.is_empty() {
        ui.text_disabled("No extra drives mapped.");
    } else {
        for (index, map) in drive_maps.iter().enumerate() {
            ui.text(format!("{}: -> {}", map.letter, map.target));
            ui.same_line();
            if ui.button(format!("Remove##drive{index}")) {
                state.remove_drive_map(&container.name, &map.letter);
            }
        }
    }

    ui.set_next_item_width(40.0);
    ui.input_text("##drive-letter", &mut state.drive_letter)
        .hint("D or E")
        .build();
    ui.same_line();
    ui.set_next_item_width(360.0);
    ui.input_text("##drive-path", &mut state.drive_path)
        .hint("/absolute/path")
        .build();
    ui.same_line();
    if ui.button("Add##drive") {
        let letter = state.drive_letter.clone();
        let path = state.drive_path.clone();
        state.add_drive_map(&container.name, &letter, &path);
    }
}

fn draw_dll_overrides(ui: &Ui, state: &mut GuiState) {
    theme::section(ui, "DLL OVERRIDES");

    let overrides: Vec<(String, String)> = state
        .tweaks
        .dll_overrides
        .iter()
        .map(|entry| (entry.dll.clone(), entry.mode.clone()))
        .collect();
    if overrides.is_empty() {
        ui.text_disabled("No DLL overrides.");
    } else {
        for (index, (dll, mode)) in overrides.iter().enumerate() {
            ui.text(format!("{dll}={mode}"));
            ui.same_line();
            if ui.button(format!("Remove##dll{index}")) {
                state.remove_dll_override(index);
            }
        }
    }

    const DLL_PRESETS: [&str; 6] = ["d3d11", "dxgi", "nvapi", "nvapi64", "mscoree", "custom"];
    let modes = ["n,b", "d", "b", "n"];
    if state.dll_new_mode >= modes.len() {
        state.dll_new_mode = 0;
    }
    let custom_index = DLL_PRESETS.len() - 1;
    let mut dll_index = DLL_PRESETS
        .iter()
        .position(|name| *name == state.dll_new_name.as_str())
        .unwrap_or(custom_index);
    if dll_index >= DLL_PRESETS.len() {
        dll_index = 0;
    }
    ui.set_next_item_width(150.0);
    if ui.combo_simple_string("##dll-preset", &mut dll_index, &DLL_PRESETS) {
        if let Some(name) = DLL_PRESETS.get(dll_index) {
            state.dll_new_name = (*name).to_string();
        }
    }
    ui.same_line();
    ui.set_next_item_width(150.0);
    ui.input_text("##dll-name", &mut state.dll_new_name)
        .hint("custom dll")
        .build();
    ui.same_line();
    ui.set_next_item_width(100.0);
    ui.combo_simple_string("##dll-mode", &mut state.dll_new_mode, &modes);
    ui.same_line();
    if ui.button("Add##dll") {
        let dll = state.dll_new_name.clone();
        let mode = modes.get(state.dll_new_mode).copied().unwrap_or("n,b");
        state.add_dll_override(&dll, mode);
    }
    ui.same_line();
    if ui.button("Save") {
        state.save_tweaks();
    }
}

fn draw_env(ui: &Ui, state: &mut GuiState) {
    theme::section(ui, "CUSTOM [env]");

    let entries: Vec<(String, String)> = match state.games.get(state.selected) {
        Some(game) => game
            .env
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        None => {
            ui.text_disabled("Select a game to edit its environment.");
            return;
        }
    };

    if entries.is_empty() {
        ui.text_disabled("No environment overrides.");
    } else {
        for (index, (key, value)) in entries.iter().enumerate() {
            ui.text(format!("{key}={value}"));
            ui.same_line();
            if ui.button(format!("Remove##env{index}")) {
                state.remove_env_var(key);
            }
        }
    }

    ui.set_next_item_width(160.0);
    ui.input_text("##env-key", &mut state.env_new_key)
        .hint("KEY")
        .build();
    ui.same_line();
    ui.set_next_item_width(240.0);
    ui.input_text("##env-value", &mut state.env_new_value)
        .hint("value")
        .build();
    ui.same_line();
    if ui.button("Add##env") {
        let key = state.env_new_key.clone();
        let value = state.env_new_value.clone();
        state.add_env_var(&key, &value);
    }
}
