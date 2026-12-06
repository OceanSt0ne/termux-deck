//! imgui widget tree for TermuxDeck.

use imgui::{Condition, Key, Ui, WindowFlags};

use crate::state::{hub_kind_label, runner_kind_label, FormState, GuiState, GuiTab};

const ACCENT: [f32; 4] = [0.34, 0.86, 1.0, 1.0];
const DIM: [f32; 4] = [0.55, 0.60, 0.66, 1.0];
const WARN: [f32; 4] = [1.0, 0.76, 0.32, 1.0];
const GOOD: [f32; 4] = [0.45, 0.90, 0.55, 1.0];
const TEXT: [f32; 4] = [0.90, 0.93, 0.96, 1.0];
const BAD: [f32; 4] = [1.0, 0.45, 0.40, 1.0];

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
            draw_tabs(ui, state);
            ui.separator();

            let available = ui.content_region_avail();
            let log_height = (available[1] * 0.24).clamp(90.0, 180.0);
            let body_height = (available[1] - log_height - 18.0).max(120.0);
            let tab = state.tab;

            ui.child_window("##body")
                .size([0.0, body_height])
                .border(true)
                .build(|| match tab {
                    GuiTab::Library => draw_library(ui, state),
                    GuiTab::Containers => draw_containers(ui, state),
                    GuiTab::Drivers => draw_drivers(ui, state),
                    GuiTab::Hub => draw_hub(ui, state),
                });

            ui.spacing();
            ui.child_window("##log")
                .size([0.0, log_height])
                .border(true)
                .build(|| draw_log(ui, state));

            ui.separator();
            let color = if state.task_busy || state.launching {
                WARN
            } else if state.status.contains("failed") || state.status.contains("could not") {
                WARN
            } else {
                DIM
            };
            ui.text_colored(color, &state.status);
            ui.same_line();
            ui.text_disabled("· F5 launch · click a game to select");
        });

    draw_modal(ui, state);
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

fn draw_tabs(ui: &Ui, state: &mut GuiState) {
    let tabs = [
        GuiTab::Library,
        GuiTab::Containers,
        GuiTab::Drivers,
        GuiTab::Hub,
    ];
    for (index, tab) in tabs.iter().enumerate() {
        let selected = state.tab == *tab;
        let label = format!(" {} ", tab.title());
        if ui
            .selectable_config(label)
            .selected(selected)
            .build()
        {
            state.set_tab(*tab);
        }
        if index + 1 < tabs.len() {
            ui.same_line();
        }
    }
}

fn draw_library(ui: &Ui, state: &mut GuiState) {
    let available = ui.content_region_avail();
    let left_width = (available[0] * 0.32).clamp(170.0, 360.0);
    let body_height = available[1].max(80.0);

    ui.child_window("##library")
        .size([left_width, body_height])
        .border(true)
        .build(|| draw_library_list(ui, state));
    ui.same_line();
    ui.child_window("##details")
        .size([0.0, body_height])
        .border(true)
        .build(|| draw_details(ui, state));
}

fn draw_library_list(ui: &Ui, state: &mut GuiState) {
    ui.text_colored(DIM, "LIBRARY");
    if ui.button("Add Game") {
        state.open_modal(crate::state::FormKind::AddGame);
    }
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
    ui.same_line();
    if ui.button("Edit") {
        state.open_modal(crate::state::FormKind::EditGame);
    }
    ui.same_line();
    if ui.button("Delete") {
        state.delete_selected_game();
        return;
    }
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
    } else if ui.button_with_size("Launch", [140.0, 30.0]) || ui.is_key_pressed(Key::F5) {
        state.request_launch();
    }
    ui.same_line();
    ui.text_colored(GOOD, game.dxvk.as_deref().unwrap_or("no dxvk"));
}

fn draw_containers(ui: &Ui, state: &mut GuiState) {
    ui.text_colored(ACCENT, "CONTAINERS");
    if ui.button("New Container") {
        state.open_modal(crate::state::FormKind::NewContainer);
    }
    ui.same_line();
    ui.text_disabled("each container is an independent WINEPREFIX");
    ui.separator();

    if state.containers.is_empty() {
        ui.text_disabled("No containers yet.");
        return;
    }

    let mut pending_delete: Option<usize> = None;
    for index in 0..state.containers.len() {
        let (name, arch, game_count, path) = {
            let container = &state.containers[index];
            (
                container.name.clone(),
                container.arch,
                container.game_count,
                container.path.clone(),
            )
        };
        let selected = index == state.selected_container;
        let label = format!("{} {}", if selected { "▶" } else { " " }, name);
        if ui.selectable_config(&label).selected(selected).build() {
            state.selected_container = index;
        }
        ui.same_line();
        ui.text_disabled(format!("{} · {} game(s)", arch.as_str(), game_count));
        ui.same_line();
        {
            let _disabled = ui.begin_disabled(game_count > 0);
            if ui.button(format!("Delete##container{index}")) {
                state.selected_container = index;
                pending_delete = Some(index);
            }
        }
        ui.text_disabled(format!("    {}", path.display()));
    }

    if let Some(index) = pending_delete {
        state.selected_container = index;
        state.delete_selected_container(false);
    }
}

fn draw_drivers(ui: &Ui, state: &mut GuiState) {
    ui.text_colored(ACCENT, "DRIVERS & RUNNERS");
    if ui.button("Auto-Scan") {
        state.start_discovery(None);
    }
    ui.same_line();
    if ui.button("Import Path") {
        state.open_modal(crate::state::FormKind::Import);
    }
    ui.same_line();
    ui.text_disabled("scans Download, home and $PREFIX");
    ui.separator();

    ui.text_colored(DIM, "DRIVERS");
    if state.drivers.is_empty() {
        ui.text_disabled("No drivers found.");
    }
    for driver in &state.drivers {
        ui.text_colored(TEXT, &driver.name);
        ui.same_line();
        let path = if driver.path.as_os_str().is_empty() {
            "host Vulkan".to_string()
        } else {
            driver.path.display().to_string()
        };
        ui.text_disabled(format!("{} · {path}", driver.kind.as_str()));
    }

    ui.separator();
    ui.text_colored(DIM, "RUNNERS");
    if state.runners.is_empty() {
        ui.text_disabled("No runners imported; system wine is used.");
        return;
    }
    for (name, kind, wineserver) in &state.runners {
        ui.text_colored(TEXT, name);
        ui.same_line();
        ui.text_disabled(runner_kind_label(*kind));
        if let Some(wineserver) = wineserver {
            ui.text_disabled(format!("    wineserver: {}", wineserver.display()));
        }
    }
}

fn draw_hub(ui: &Ui, state: &mut GuiState) {
    ui.text_colored(ACCENT, "REMOTE HUB");
    ui.text_disabled("GitHub releases for drivers, Wine runners and DXVK builds.");
    ui.separator();

    for index in 0..state.hub_sources.len() {
        let (name, kind, description, repo) = {
            let source = &state.hub_sources[index];
            (
                source.name.clone(),
                source.kind,
                source.description.clone(),
                source.repo.clone(),
            )
        };
        ui.text_colored(TEXT, &name);
        ui.same_line();
        ui.text_disabled(hub_kind_label(kind));
        ui.same_line();
        if ui.button(format!("Download##hub{index}")) {
            state.start_download(name.clone(), kind);
        }
        if let Some(repo) = repo {
            ui.text_disabled(format!("    {repo}"));
        }
        if let Some(description) = description {
            ui.text_disabled(format!("    {description}"));
        }
    }

    ui.separator();
    ui.text_colored(DIM, "CUSTOM SOURCE");
    ui.text_disabled("Builtin name, owner/repo, or an archive URL.");
    ui.set_next_item_width(320.0);
    ui.input_text("##hub-input", &mut state.hub_input).build();
    ui.same_line();
    let kinds = ["driver", "runner", "dxvk"];
    ui.set_next_item_width(110.0);
    if state.hub_kind >= kinds.len() {
        state.hub_kind = 0;
    }
    ui.combo_simple_string("##hub-kind", &mut state.hub_kind, &kinds);
    ui.same_line();
    if ui.button("Download custom") && !state.hub_input.trim().is_empty() {
        let query = state.hub_input.trim().to_string();
        let kind = match state.hub_kind {
            1 => tdeck_core::HubKind::Runner,
            2 => tdeck_core::HubKind::Dxvk,
            _ => tdeck_core::HubKind::Driver,
        };
        state.start_download(query, kind);
    }
}

fn draw_modal(ui: &Ui, state: &mut GuiState) {
    if state.modal.is_none() {
        return;
    }
    if ui.is_key_pressed(Key::Escape) {
        state.close_modal();
        return;
    }

    let Some(mut modal) = state.modal.take() else {
        return;
    };
    let [width, height] = ui.io().display_size;
    let window_size = [
        (width * 0.45).clamp(340.0, 620.0),
        (height * 0.50).clamp(220.0, 460.0),
    ];
    let position = [
        ((width - window_size[0]) * 0.5).max(0.0),
        ((height - window_size[1]) * 0.5).max(0.0),
    ];

    let mut submitted = false;
    let mut cancelled = false;
    ui.window("##modal")
        .position(position, Condition::Always)
        .size(window_size, Condition::Always)
        .flags(
            WindowFlags::NO_SAVED_SETTINGS
                | WindowFlags::NO_COLLAPSE
                | WindowFlags::NO_RESIZE,
        )
        .build(|| draw_form(ui, &mut modal, &mut submitted, &mut cancelled));

    state.modal = Some(modal);
    if submitted {
        state.submit_modal();
    } else if cancelled {
        state.close_modal();
    }
}

fn draw_form(
    ui: &Ui,
    modal: &mut FormState,
    submitted: &mut bool,
    cancelled: &mut bool,
) {
    ui.text_colored(ACCENT, &modal.title);
    ui.separator();
    for index in 0..modal.fields.len() {
        ui.text_colored(DIM, modal.fields[index].0.clone());
        let id = format!("##field{index}");
        ui.set_next_item_width(-1.0);
        ui.input_text(id, &mut modal.fields[index].1).build();
    }
    for hint in &modal.hints {
        ui.text_disabled(hint);
    }
    if let Some(error) = &modal.error {
        ui.text_colored(BAD, error);
    }
    ui.separator();
    if ui.button_with_size("OK", [110.0, 28.0]) {
        *submitted = true;
    }
    ui.same_line();
    if ui.button_with_size("Cancel", [110.0, 28.0]) {
        *cancelled = true;
    }
    ui.same_line();
    ui.text_disabled("Esc closes");
}

fn draw_log(ui: &Ui, state: &GuiState) {
    ui.text_colored(ACCENT, "LAUNCH LOG");
    ui.separator();
    let sticky = (ui.scroll_y() - ui.scroll_max_y()).abs() < 2.0;
    let start = state.log.len().saturating_sub(400);
    for line in &state.log[start..] {
        if line.starts_with("[stderr]") {
            ui.text_colored(WARN, line);
        } else if line.starts_with("launch failed")
            || line.starts_with("task failed")
            || line.starts_with("discover:")
            || line.starts_with("error:")
        {
            ui.text_colored(BAD, line);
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
