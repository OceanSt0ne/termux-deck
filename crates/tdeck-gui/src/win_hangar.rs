//! Hangar window: containers, drive maps and DLL overrides.

use imgui::{Condition, Ui, WindowFlags};

use crate::state::{FormKind, GuiState};
use crate::theme;
use tdeck_core::models::DriveMap;
use tdeck_core::tweaks::WINDOWS_VERSIONS;

pub fn draw(ui: &Ui, state: &mut GuiState) {
    ui.window("Hangar - Containers, Registry & DLL Overrides")
        .position([16.0, 512.0], Condition::FirstUseEver)
        .size([780.0, 430.0], Condition::FirstUseEver)
        .flags(WindowFlags::NO_SAVED_SETTINGS)
        .build(|| {
            draw_containers(ui, state);
            ui.separator();
            draw_drive_maps(ui, state);
            ui.separator();
            draw_dll_overrides(ui, state);
            ui.separator();
            draw_env(ui, state);
            ui.separator();
            ui.text_disabled(&state.status);
        });
}

fn draw_containers(ui: &Ui, state: &mut GuiState) {
    theme::heading(ui, "CONTAINERS");

    let rows: Vec<(String, &'static str, usize, String)> = state
        .containers
        .iter()
        .map(|container| {
            (
                container.name.clone(),
                container.arch.as_str(),
                container.game_count,
                container
                    .windows_version
                    .clone()
                    .unwrap_or_else(|| "default".to_string()),
            )
        })
        .collect();

    if rows.is_empty() {
        ui.text_disabled("No containers yet.");
    } else {
        for (index, (name, arch, game_count, version)) in rows.iter().enumerate() {
            let selected = index == state.selected_container;
            let label = format!(
                "{} {name} | {arch} | {game_count} games | {version}",
                if selected { ">" } else { " " }
            );
            if ui.selectable_config(&label).selected(selected).build() {
                state.selected_container = index;
            }
        }
    }

    if ui.button("New Container") {
        state.open_modal(FormKind::NewContainer);
    }
    ui.same_line();
    ui.set_next_item_width(150.0);
    ui.input_text("##clone-target", &mut state.clone_target)
        .hint("clone target")
        .build();
    ui.same_line();
    if ui.button("Clone") {
        let target = state.clone_target.clone();
        state.clone_selected_container(&target);
    }
    ui.same_line();
    let delete_blocked = state
        .containers
        .get(state.selected_container)
        .map(|container| container.game_count > 0)
        .unwrap_or(true);
    {
        let _disabled = ui.begin_disabled(delete_blocked);
        if ui.button("Delete") {
            state.delete_selected_container(false);
        }
    }

    let Some(container) = state.containers.get(state.selected_container).cloned() else {
        ui.text_disabled("Select a container to configure it.");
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
    ui.text_disabled("Windows version");
    ui.same_line();
    if ui.combo_simple_string("##windows-version", &mut version_index, WINDOWS_VERSIONS) {
        let version = WINDOWS_VERSIONS[version_index];
        state.set_container_windows_version(&container.name, version);
    }

    let services = ["Full", "Essential"];
    let mut services_index = if container.services_mode.as_deref() == Some("essential") {
        1
    } else {
        0
    };
    ui.text_disabled("Services");
    ui.same_line();
    if ui.combo_simple_string("##services", &mut services_index, &services) {
        state.set_container_services(&container.name, services_index == 1);
    }
}

fn draw_drive_maps(ui: &Ui, state: &mut GuiState) {
    let Some(container) = state.containers.get(state.selected_container).cloned() else {
        theme::section(ui, "DRIVE MAPS");
        ui.text_disabled("Select a container first.");
        return;
    };
    draw_drive_maps_for(ui, state, &container.name, &container.drive_maps);
}

fn draw_drive_maps_for(ui: &Ui, state: &mut GuiState, container: &str, drive_maps: &[DriveMap]) {
    theme::section(ui, "DRIVE MAPS");
    if drive_maps.is_empty() {
        ui.text_disabled("No extra drives mapped.");
    } else {
        for (index, map) in drive_maps.iter().enumerate() {
            ui.text(format!("{}: -> {}", map.letter, map.target));
            ui.same_line();
            if ui.button(format!("Remove##drive{index}")) {
                state.remove_drive_map(container, &map.letter);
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
        state.add_drive_map(container, &letter, &path);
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

    let modes = ["n,b", "d", "b", "n"];
    if state.dll_new_mode >= modes.len() {
        state.dll_new_mode = 0;
    }
    const DLL_PRESETS: [&str; 6] = ["d3d11", "dxgi", "nvapi", "nvapi64", "mscoree", "custom"];
    let custom_index = DLL_PRESETS.len() - 1;
    let mut dll_index = DLL_PRESETS
        .iter()
        .position(|name| *name == state.dll_new_name.as_str())
        .unwrap_or(custom_index);
    ui.set_next_item_width(150.0);
    if ui.combo_simple_string("##dll-preset", &mut dll_index, &DLL_PRESETS) {
        state.dll_new_name = DLL_PRESETS[dll_index].to_string();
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
        let mode = modes[state.dll_new_mode].to_string();
        state.add_dll_override(&dll, &mode);
    }
    ui.same_line();
    if ui.button("Save") {
        state.save_tweaks();
    }
}

fn draw_env(ui: &Ui, state: &mut GuiState) {
    theme::section(ui, "CUSTOM [env]");

    let entries: Vec<(String, String)> = match state.selected_game() {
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
