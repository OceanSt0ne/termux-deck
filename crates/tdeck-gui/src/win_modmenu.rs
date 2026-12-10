//! Cockpit windows for tuning: the Mod Menu (graphics / drivers / shaders) and
//! the Engine Room (Box64 / FEX & Wine).

use imgui::{Condition, Ui, WindowFlags};

use tdeck_core::tweaks::{
    AUDIO_BACKENDS, DXVK_HUD_ITEMS, ENGINE_PRESETS, ENGINE_PRESET_LABELS, GLSL_VERSION_OVERRIDES,
    GL_VERSION_OVERRIDES, MOUSE_WARP_MODES, OFFSCREEN_MODES, PRESENT_MODES, RESOLUTIONS,
    TU_DEBUG_FLAGS, VKD3D_OPTIONS,
};

use crate::state::{FormKind, GuiState};
use crate::theme;
use tdeck_core::RunnerKind;

/// Checkbox list for one `Vec<String>` flag set. Returns true when changed.
fn flag_checkboxes(ui: &Ui, group: &str, flags: &[&str], values: &mut Vec<String>) -> bool {
    let mut changed = false;
    for flag in flags {
        let mut enabled = values.iter().any(|value| value.as_str() == *flag);
        if ui.checkbox(format!("{flag}##{group}"), &mut enabled) {
            if enabled {
                if !values.iter().any(|value| value.as_str() == *flag) {
                    values.push((*flag).to_string());
                }
            } else {
                values.retain(|value| value.as_str() != *flag);
            }
            changed = true;
        }
    }
    changed
}

/// Combo over static string options. Copies the current value, finds its index
/// and only writes back when the user actually picks another entry.
fn combo_str(ui: &Ui, label: &str, options: &[&str], current: &mut String) -> bool {
    if options.is_empty() {
        return false;
    }
    let mut index = options
        .iter()
        .position(|option| *option == current.as_str())
        .unwrap_or(0);
    ui.set_next_item_width(220.0);
    if ui.combo_simple_string(label, &mut index, options) {
        if let Some(chosen) = options.get(index) {
            if current.as_str() != *chosen {
                *current = (*chosen).to_string();
                return true;
            }
        }
    }
    false
}

/// One-line busy indicator plus the last status message.
fn draw_task_status(ui: &Ui, state: &GuiState) {
    ui.separator();
    if state.task_busy() {
        let label = if state.task_label.is_empty() {
            "busy".to_string()
        } else {
            format!("busy: {}", state.task_label)
        };
        ui.text_colored(theme::ACCENT, label);
    } else {
        ui.text_disabled("idle");
    }
    ui.same_line();
    ui.text_disabled(&state.status);
}

/// Mod Menu - graphics, drivers and shaders.
pub fn draw_graphics(ui: &Ui, state: &mut GuiState) {
    ui.window("Drivers & Hub")
        .position([592.0, 70.0], Condition::FirstUseEver)
        .size([520.0, 520.0], Condition::FirstUseEver)
        .flags(WindowFlags::NO_SAVED_SETTINGS)
        .build(|| {
            let mut changed = false;

            theme::heading(ui, "DRIVERS & HUB");
            if ui.button("+ Import Driver") {
                state.open_modal(FormKind::Import);
            }
            ui.same_line();
            if ui.button("Refresh") {
                state.refresh();
            }

            ui.set_next_item_width(-1.0);
            ui.input_text("##driver-search", &mut state.driver_search)
                .hint("Search drivers...")
                .build();

            let rows: Vec<(usize, String, &'static str, String)> = state
                .filtered_drivers()
                .into_iter()
                .filter_map(|index| {
                    state.drivers.get(index).map(|driver| {
                        (
                            index,
                            driver.name.clone(),
                            driver.kind.as_str(),
                            driver.api_version.clone(),
                        )
                    })
                })
                .collect();

            ui.child_window("##drivers")
                .size([0.0, 110.0])
                .border(true)
                .build(|| {
                    if rows.is_empty() {
                        ui.text_disabled("No drivers match.");
                    }
                    for (index, name, kind, api_version) in &rows {
                        let selected = *index == state.selected_driver;
                        let marker = if selected { ">" } else { " " };
                        let label = format!("{marker} {name} | {kind} | API {api_version}");
                        if ui
                            .selectable_config(format!("{label}##driver{index}"))
                            .selected(selected)
                            .build()
                        {
                            state.selected_driver = *index;
                        }
                    }
                });

            let selected_driver = state.selected_driver_name().unwrap_or("system").to_string();
            {
                let _disabled = ui.begin_disabled(state.task_busy());
                if ui.button("Test Vulkan ICD") {
                    state.test_selected_driver_icd();
                }
            }
            ui.same_line();
            ui.text_disabled(format!("selected: {selected_driver}"));

            if let Some(report) = state.driver_test.as_ref() {
                let (verdict, color) = if report.ok {
                    ("OK", theme::OK)
                } else {
                    ("FAILED", theme::DANGER)
                };
                ui.text_colored(color, format!("{} | {verdict}", state.driver_test_driver));
                ui.same_line();
                ui.text_disabled(format!(
                    "icd {} | library {} | vulkaninfo {} | exit {}",
                    report.icd_ok,
                    report.library_ok,
                    report.vulkaninfo_ok,
                    report
                        .exit_code
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "-".to_string())
                ));
                if !report.message.is_empty() {
                    ui.text_wrapped(&report.message);
                }
                ui.child_window("##driver-test-output")
                    .size([0.0, 110.0])
                    .border(true)
                    .build(|| {
                        if report.output.trim().is_empty() {
                            ui.text_disabled("no output");
                        } else {
                            ui.text_wrapped(&report.output);
                        }
                    });
            } else {
                ui.text_disabled("No driver test yet.");
            }

            theme::section(ui, "HUB");
            let sources: Vec<(String, tdeck_core::HubKind, Option<String>, Option<String>)> = state
                .hub_sources
                .iter()
                .map(|source| {
                    (
                        source.name.clone(),
                        source.kind,
                        source.repo.clone(),
                        source.url.clone(),
                    )
                })
                .collect();
            ui.child_window("##hub-sources")
                .size([0.0, 90.0])
                .border(true)
                .build(|| {
                    if sources.is_empty() {
                        ui.text_disabled("No hub sources.");
                    }
                    for (name, kind, repo, url) in &sources {
                        ui.text(name);
                        ui.same_line();
                        ui.text_disabled(crate::state::hub_kind_label(*kind));
                        if let Some(location) = repo.as_ref().or(url.as_ref()) {
                            ui.text_disabled(format!("    {location}"));
                        }
                    }
                });
            if ui.button("Open Remote Hub") {
                state.open_modal(FormKind::Hub);
            }
            ui.same_line();
            if ui.button("Auto-Scan") {
                state.start_discovery(None);
            }

            theme::section(ui, "DXVK BUILDS");
            let dxvk_count = state.dxvk_profiles.len();
            let current_dxvk = state
                .games
                .get(state.selected)
                .and_then(|game| game.dxvk.clone());
            let mut dxvk_options = vec!["none".to_string()];
            dxvk_options.extend(
                state
                    .dxvk_profiles
                    .iter()
                    .map(|profile| profile.name.clone()),
            );
            let mut dxvk_index = current_dxvk
                .as_ref()
                .and_then(|name| dxvk_options.iter().position(|option| option == name))
                .unwrap_or(0);
            ui.set_next_item_width(220.0);
            if ui.combo_simple_string("DXVK build", &mut dxvk_index, &dxvk_options) {
                let chosen = if dxvk_index == 0 {
                    None
                } else {
                    dxvk_options.get(dxvk_index).cloned()
                };
                state.set_dxvk(chosen.as_deref());
            }
            ui.same_line();
            ui.text_disabled(format!("{dxvk_count} build(s)"));
            ui.same_line();
            if ui.button("Remote Hub##dxvk") {
                state.open_modal(FormKind::Hub);
            }

            theme::section(ui, "CONTAINER & RUNNER");
            let container_names: Vec<String> = state
                .containers
                .iter()
                .map(|container| container.name.clone())
                .collect();
            let current_container = state
                .games
                .get(state.selected)
                .map(|game| game.container.clone());
            if let Some(current_container) = current_container {
                if container_names.is_empty() {
                    ui.text_disabled("No containers available.");
                } else {
                    let mut container_index = container_names
                        .iter()
                        .position(|name| name == &current_container)
                        .unwrap_or(0);
                    ui.set_next_item_width(220.0);
                    if ui.combo_simple_string("Container", &mut container_index, &container_names) {
                        if let Some(chosen) = container_names.get(container_index) {
                            state.set_container(chosen);
                        }
                    }
                }

                // Box64/FEX are CPU translators, not launchable runners.
                let mut runner_names = vec!["system".to_string()];
                for runner in &state.runners {
                    if matches!(runner.kind, RunnerKind::Box64 | RunnerKind::Fex) {
                        continue;
                    }
                    if !runner_names.iter().any(|name| name == &runner.name) {
                        runner_names.push(runner.name.clone());
                    }
                }
                let current_runner = state
                    .games
                    .get(state.selected)
                    .map(|game| game.runner.clone())
                    .unwrap_or_else(|| "system".to_string());
                let mut runner_index = runner_names
                    .iter()
                    .position(|name| name == &current_runner)
                    .unwrap_or(0);
                ui.set_next_item_width(220.0);
                if ui.combo_simple_string("Runner", &mut runner_index, &runner_names) {
                    if let Some(chosen) = runner_names.get(runner_index) {
                        let chosen = chosen.as_str();
                        state.set_runner((chosen != "system").then_some(chosen));
                    }
                }
            } else {
                ui.text_disabled("No game selected.");
            }

            if !RESOLUTIONS.is_empty() {
                if let Some(mut game) = state.games.get(state.selected).cloned() {
                    let mut resolution_index = RESOLUTIONS
                        .iter()
                        .position(|resolution| *resolution == game.resolution.as_str())
                        .unwrap_or(0);
                    ui.set_next_item_width(220.0);
                    if ui.combo_simple_string("Resolution", &mut resolution_index, RESOLUTIONS) {
                        if let Some(resolution) = RESOLUTIONS.get(resolution_index) {
                            game.resolution = (*resolution).to_string();
                            // Keep unsaved editor tweaks: save_profile reloads tweaks
                            // from disk, so persist the current state first.
                            game.tweaks = state.tweaks.clone();
                            state.save_profile(game);
                        }
                    }
                } else {
                    ui.text_disabled("No game selected.");
                }
            }

            theme::section(ui, "TURNIP / MESA");
            if flag_checkboxes(
                ui,
                "tu_debug",
                TU_DEBUG_FLAGS,
                &mut state.tweaks.graphics.tu_debug,
            ) {
                changed = true;
            }
            if combo_str(
                ui,
                "WSI present mode",
                PRESENT_MODES,
                &mut state.tweaks.graphics.wsi_present_mode,
            ) {
                changed = true;
            }
            if ui.checkbox("MESA_NO_ERROR", &mut state.tweaks.graphics.mesa_no_error) {
                changed = true;
            }
            if combo_str(
                ui,
                "GL version override",
                GL_VERSION_OVERRIDES,
                &mut state.tweaks.graphics.gl_version_override,
            ) {
                changed = true;
            }
            if combo_str(
                ui,
                "GLSL version override",
                GLSL_VERSION_OVERRIDES,
                &mut state.tweaks.graphics.glsl_version_override,
            ) {
                changed = true;
            }

            theme::section(ui, "DXVK / VKD3D");
            if flag_checkboxes(
                ui,
                "dxvk_hud",
                DXVK_HUD_ITEMS,
                &mut state.tweaks.graphics.dxvk_hud,
            ) {
                changed = true;
            }
            if ui.checkbox("DXVK_ASYNC", &mut state.tweaks.graphics.dxvk_async) {
                changed = true;
            }
            if ui.checkbox(
                "DXVK_STATE_CACHE",
                &mut state.tweaks.graphics.dxvk_state_cache,
            ) {
                changed = true;
            }
            if ui
                .slider_config("DXVK frame limit", 0u32, 144u32)
                .build(&mut state.tweaks.graphics.dxvk_frame_rate)
            {
                changed = true;
            }
            if flag_checkboxes(
                ui,
                "vkd3d",
                VKD3D_OPTIONS,
                &mut state.tweaks.graphics.vkd3d_config,
            ) {
                changed = true;
            }

            theme::section(ui, "DISPLAY");
            if ui
                .slider_config("DPI", 96u32, 240u32)
                .build(&mut state.tweaks.graphics.dpi)
            {
                changed = true;
            }
            if combo_str(
                ui,
                "Offscreen mode",
                OFFSCREEN_MODES,
                &mut state.tweaks.graphics.offscreen_mode,
            ) {
                changed = true;
            }
            if ui
                .slider_config("Video memory (MB)", 512u32, 8192u32)
                .build(&mut state.tweaks.graphics.video_memory_mb)
            {
                changed = true;
            }
            if combo_str(
                ui,
                "Mouse warp",
                MOUSE_WARP_MODES,
                &mut state.tweaks.graphics.mouse_warp,
            ) {
                changed = true;
            }

            if changed {
                state.tweaks_dirty = true;
            }

            ui.separator();
            if ui.button_with_size("Save to profile", [150.0, 28.0]) {
                state.save_tweaks();
            }
            ui.same_line();
            if ui.button_with_size("Reload", [110.0, 28.0]) {
                state.load_tweaks_for_selected();
            }
            draw_task_status(ui, state);
        });
}

/// Engine Room - Box64 / FEX and Wine tuning.
pub fn draw_engine(ui: &Ui, state: &mut GuiState) {
    ui.window("Advanced Overrides")
        .position([1128.0, 70.0], Condition::FirstUseEver)
        .size([520.0, 520.0], Condition::FirstUseEver)
        .flags(WindowFlags::NO_SAVED_SETTINGS)
        .build(|| {
            let mut changed = false;

            let mut preset_index = ENGINE_PRESETS
                .iter()
                .position(|preset| *preset == state.tweaks.perf_preset)
                .unwrap_or(1);
            ui.set_next_item_width(220.0);
            if ui.combo_simple_string("Perf preset", &mut preset_index, &ENGINE_PRESET_LABELS) {
                if let Some(preset) = ENGINE_PRESETS.get(preset_index).copied() {
                    state.apply_perf_preset(preset);
                }
            }
            ui.same_line();
            if let Some(preset) = ENGINE_PRESETS.get(preset_index) {
                ui.text_disabled(preset.engine_label());
            }

            if ui.collapsing_header("Box64 DynaRec (Advanced)", imgui::TreeNodeFlags::empty()) {
                if ui
                    .slider_config("BIGBLOCK", 0u8, 3u8)
                    .build(&mut state.tweaks.box64.bigblock)
                {
                    changed = true;
                }
                if ui
                    .slider_config("STRONGMEM", 0u8, 3u8)
                    .build(&mut state.tweaks.box64.strongmem)
                {
                    changed = true;
                }
                if ui
                    .slider_config("SAFEFLAGS", 0u8, 2u8)
                    .build(&mut state.tweaks.box64.safeflags)
                {
                    changed = true;
                }
                if ui.checkbox("FASTNAN", &mut state.tweaks.box64.fastnan) {
                    changed = true;
                }
                if ui.checkbox("FASTROUND", &mut state.tweaks.box64.fastround) {
                    changed = true;
                }
                if ui.checkbox("X87DOUBLE", &mut state.tweaks.box64.x87double) {
                    changed = true;
                }
                if ui.checkbox("WAIT", &mut state.tweaks.box64.wait) {
                    changed = true;
                }
                if ui.checkbox("CALLRET", &mut state.tweaks.box64.callret) {
                    changed = true;
                }
                if ui.checkbox("ALIGNED_ATOMICS", &mut state.tweaks.box64.aligned_atomics) {
                    changed = true;
                }
                if ui
                    .slider_config("LOG", 0u8, 3u8)
                    .build(&mut state.tweaks.box64.log)
                {
                    changed = true;
                }
                if ui.checkbox("NOBANNER", &mut state.tweaks.box64.nobanner) {
                    changed = true;
                }
                if ui.checkbox("SHOWSEGV", &mut state.tweaks.box64.showsegv) {
                    changed = true;
                }
            }

            theme::section(ui, "WINE / PROTON");
            if ui.checkbox("ESYNC", &mut state.tweaks.wine.esync) {
                changed = true;
            }
            if ui.checkbox("FSYNC", &mut state.tweaks.wine.fsync) {
                changed = true;
            }
            if ui.checkbox(
                "LARGE_ADDRESS_AWARE",
                &mut state.tweaks.wine.large_address_aware,
            ) {
                changed = true;
            }
            if ui.checkbox(
                "STAGING_SHARED_MEMORY",
                &mut state.tweaks.wine.staging_shared_memory,
            ) {
                changed = true;
            }
            ui.set_next_item_width(240.0);
            if ui
                .input_text("CPU topology", &mut state.tweaks.wine.cpu_topology)
                .hint("e.g. 4:4,5,6,7")
                .build()
            {
                changed = true;
            }
            if combo_str(
                ui,
                "Audio backend",
                AUDIO_BACKENDS,
                &mut state.tweaks.wine.audio_backend,
            ) {
                changed = true;
            }
            if ui
                .slider_config("Pulse latency (ms)", 30u32, 150u32)
                .build(&mut state.tweaks.wine.pulse_latency_ms)
            {
                changed = true;
            }

            theme::section(ui, "SERVICES");
            if let Some(container) = state.containers.get(state.selected_container).cloned() {
                let mut services_index = if container.services_mode.as_deref() == Some("essential")
                {
                    1
                } else {
                    0
                };
                ui.set_next_item_width(220.0);
                if ui.combo_simple_string(
                    "Container services",
                    &mut services_index,
                    &["Full", "Essential"],
                ) {
                    state.set_container_services(&container.name, services_index == 1);
                }
            } else {
                ui.text_disabled("No container selected.");
            }

            if changed {
                state.tweaks_dirty = true;
            }

            ui.separator();
            if ui.button_with_size("Save to profile", [150.0, 28.0]) {
                state.save_tweaks();
            }
            ui.same_line();
            if ui.button_with_size("Reload", [110.0, 28.0]) {
                state.load_tweaks_for_selected();
            }
            draw_task_status(ui, state);
        });
}
