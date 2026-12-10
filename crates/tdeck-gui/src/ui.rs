//! imgui widget tree for TermuxDeck.
//!
//! The cockpit is a set of independent floating windows driven by
//! [`crate::state::WindowVisibility`].

use imgui::{Condition, Key, Ui, WindowFlags};

use crate::state::{release_label, FormKind, FormState, GuiState};

const ACCENT: [f32; 4] = [0.34, 0.86, 1.0, 1.0];
const DIM: [f32; 4] = [0.55, 0.60, 0.66, 1.0];
const WARN: [f32; 4] = [1.0, 0.76, 0.32, 1.0];
const BAD: [f32; 4] = [1.0, 0.45, 0.40, 1.0];

/// Draw one cockpit frame. Floating windows sit on the tactical desktop; the
/// fixed top bar is always present and the modal form is drawn last.
pub fn draw(ui: &Ui, state: &mut GuiState) {
    crate::topbar::draw(ui, state);

    if state.windows.library {
        crate::win_library::draw(ui, state);
    }
    if state.windows.modmenu {
        crate::win_modmenu::draw_graphics(ui, state);
    }
    if state.windows.engine_room {
        crate::win_modmenu::draw_engine(ui, state);
    }
    if state.windows.hangar {
        crate::win_containers::draw(ui, state);
    }
    if state.windows.telemetry {
        crate::win_telemetry::draw(ui, state);
    }

    if state.modal.is_none() && ui.is_key_pressed(Key::F5) {
        state.request_launch();
    }
    if state.modal.is_none() && ui.is_key_pressed(Key::Escape) {
        state.delete_confirm = None;
        state.pending_game_delete = None;
    }

    draw_modal(ui, state);
}

fn draw_modal(ui: &Ui, state: &mut GuiState) {
    if state.modal.is_none() {
        return;
    }
    if ui.is_key_pressed(Key::Escape) {
        state.close_modal();
        return;
    }

    let is_hub = state
        .modal
        .as_ref()
        .map(|modal| modal.kind == FormKind::Hub)
        .unwrap_or(false);
    if is_hub {
        draw_hub_modal(ui, state);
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
    let (driver_choices, runner_choices) = if modal.kind == FormKind::NewContainer {
        (state.driver_choices(), state.runner_choices())
    } else {
        (Vec::new(), Vec::new())
    };
    ui.window("##modal")
        .position(position, Condition::Always)
        .size(window_size, Condition::Always)
        .flags(WindowFlags::NO_SAVED_SETTINGS | WindowFlags::NO_COLLAPSE | WindowFlags::NO_RESIZE)
        .build(|| {
            draw_form(
                ui,
                &mut modal,
                &driver_choices,
                &runner_choices,
                &mut submitted,
                &mut cancelled,
            )
        });

    state.modal = Some(modal);
    if submitted {
        state.submit_modal();
    } else if cancelled {
        state.close_modal();
    }
}

/// One Remote Hub catalogue row copied out of [`GuiState`].
struct HubRow {
    name: String,
    kind: tdeck_core::HubKind,
    repo: Option<String>,
    url: Option<String>,
    description: Option<String>,
}

/// Visual catalogue for the Remote Hub. Sources are copied out first so the
/// install/close actions can run after the window closure without borrows.
fn draw_hub_modal(ui: &Ui, state: &mut GuiState) {
    let Some(mut modal) = state.modal.take() else {
        return;
    };
    let sources: Vec<HubRow> = state
        .hub_sources
        .iter()
        .map(|source| HubRow {
            name: source.name.clone(),
            kind: source.kind,
            repo: source.repo.clone(),
            url: source.url.clone(),
            description: source.description.clone(),
        })
        .collect();
    let selected_source = state.hub_selected_source.clone();
    let versions = state.hub_versions.clone();
    let release_labels: Vec<String> = versions.iter().map(release_label).collect();
    let mut version_index = state.hub_version_index;
    let hub_status = state.hub_status.clone();
    let hub_error = state.hub_error.clone();
    let task_busy = state.task_busy();
    let task_label = state.task_label.clone();
    let download_progress = state.download_progress.clone();

    let [width, height] = ui.io().display_size;
    let window_size = [
        (width * 0.55).clamp(420.0, 860.0),
        (height * 0.72).clamp(320.0, 640.0),
    ];
    let position = [
        ((width - window_size[0]) * 0.5).max(0.0),
        ((height - window_size[1]) * 0.5).max(0.0),
    ];

    let mut select_source: Option<String> = None;
    let mut fetch_versions = false;
    let mut install_selected = false;
    let mut install: Option<(String, tdeck_core::HubKind)> = None;
    let mut download_custom = false;
    let mut close = false;

    ui.window("Remote Hub")
        .position(position, Condition::Always)
        .size(window_size, Condition::Always)
        .flags(WindowFlags::NO_SAVED_SETTINGS | WindowFlags::NO_COLLAPSE | WindowFlags::NO_RESIZE)
        .build(|| {
            ui.text_colored(ACCENT, &modal.title);
            ui.separator();
            ui.text_disabled(
                "Install a built-in source, or enter a custom name, owner/repo or URL.",
            );
            ui.child_window("##hub-source-list")
                .size([0.0, 220.0])
                .border(true)
                .build(|| {
                    if sources.is_empty() {
                        ui.text_disabled("No hub sources available.");
                    }
                    for (index, source) in sources.iter().enumerate() {
                        let selected = selected_source.as_deref() == Some(source.name.as_str());
                        let marker = if selected { ">" } else { " " };
                        if ui
                            .selectable_config(format!(
                                "{marker} {}##hub-source{index}",
                                source.name
                            ))
                            .selected(selected)
                            .build()
                        {
                            select_source = Some(source.name.clone());
                        }
                        ui.same_line();
                        ui.text_disabled(hub_category(source.kind));
                        ui.same_line();
                        if ui.button(format!("Install##hub{index}")) {
                            install = Some((source.name.clone(), source.kind));
                        }
                        if let Some(location) = source.repo.as_ref().or(source.url.as_ref()) {
                            ui.text_disabled(format!("    {location}"));
                        }
                        if let Some(description) = &source.description {
                            ui.text_disabled(format!("    {description}"));
                        }
                        ui.separator();
                    }
                });

            ui.separator();
            ui.text_colored(DIM, "VERSION / RELEASE");
            if let Some(name) = selected_source.as_deref() {
                ui.text_disabled(format!("Source: {name}"));
            } else {
                ui.text_disabled("Select a source above to browse versions.");
            }
            let no_source = selected_source.is_none();
            {
                let _disabled = ui.begin_disabled(no_source || task_busy);
                if ui.button("Fetch Versions") {
                    fetch_versions = true;
                }
            }

            if !release_labels.is_empty() {
                if version_index >= release_labels.len() {
                    version_index = 0;
                }
                ui.text_disabled("Version / Release");
                ui.same_line();
                ui.set_next_item_width(420.0);
                ui.combo_simple_string("##hub-version", &mut version_index, &release_labels);
                if let Some(release) = versions.get(version_index) {
                    ui.text_disabled(format!("Tag: {}", release.tag));
                    if release.assets.is_empty() {
                        ui.text_disabled("Assets: (source build)");
                    } else {
                        let names = release
                            .assets
                            .iter()
                            .map(|asset| asset.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        ui.text_disabled(format!("Assets: {names}"));
                    }
                }
                {
                    let _disabled = ui.begin_disabled(no_source || task_busy);
                    if ui.button("Install Selected Version") {
                        install_selected = true;
                    }
                }
            } else if !no_source {
                ui.text_disabled("No versions fetched yet.");
            }

            if let Some(progress) = download_progress.as_ref() {
                crate::theme::download_progress_bar(ui, progress);
            }

            if task_busy {
                ui.text_colored(
                    WARN,
                    if task_label.is_empty() {
                        "busy"
                    } else {
                        task_label.as_str()
                    },
                );
            } else if let Some(error) = &hub_error {
                ui.text_colored(BAD, error);
            } else if !hub_status.is_empty() {
                ui.text_disabled(&hub_status);
            }

            ui.separator();
            ui.text_colored(DIM, "CUSTOM SOURCE");
            ui.set_next_item_width(320.0);
            ui.input_text("##hub-custom", &mut modal.fields[0].1)
                .build();
            ui.same_line();
            let kinds = ["driver", "runner", "dxvk"];
            let mut kind_index = kinds
                .iter()
                .position(|kind| kind.eq_ignore_ascii_case(modal.fields[1].1.trim()))
                .unwrap_or(0);
            ui.set_next_item_width(110.0);
            if ui.combo_simple_string("##hub-kind", &mut kind_index, &kinds) {
                modal.fields[1].1 = kinds[kind_index].to_string();
            }
            ui.same_line();
            if ui.button("Download custom") {
                download_custom = true;
            }
            if let Some(error) = &modal.error {
                ui.text_colored(BAD, error);
            }
            ui.separator();
            if ui.button_with_size("Close", [110.0, 28.0]) {
                close = true;
            }
            ui.same_line();
            ui.text_disabled("Esc closes");
        });

    if let Some(name) = select_source {
        state.select_hub_source(&name);
    }
    if !versions.is_empty() && version_index != state.hub_version_index {
        state.select_hub_version(version_index);
    }
    if let Some((name, kind)) = install {
        state.close_modal();
        state.start_download(name, kind);
        return;
    }
    if fetch_versions {
        state.fetch_hub_versions();
    }
    if install_selected {
        state.install_selected_hub_version();
    }
    if download_custom {
        state.modal = Some(modal);
        state.submit_modal();
    } else if close {
        state.close_modal();
    } else {
        state.modal = Some(modal);
    }
}

fn hub_category(kind: tdeck_core::HubKind) -> &'static str {
    match kind {
        tdeck_core::HubKind::Driver => "Driver",
        tdeck_core::HubKind::Runner => "Runner",
        tdeck_core::HubKind::Dxvk => "DXVK",
    }
}

fn draw_form(
    ui: &Ui,
    modal: &mut FormState,
    driver_choices: &[String],
    runner_choices: &[(String, String)],
    submitted: &mut bool,
    cancelled: &mut bool,
) {
    ui.text_colored(ACCENT, &modal.title);
    ui.separator();
    for index in 0..modal.fields.len() {
        ui.text_colored(DIM, modal.fields[index].0.clone());
        let id = format!("##field{index}");
        ui.set_next_item_width(-1.0);
        match (modal.kind, index) {
            (FormKind::NewContainer, 2) if !driver_choices.is_empty() => {
                let current = driver_choices
                    .iter()
                    .position(|name| name == &modal.fields[index].1)
                    .unwrap_or(0);
                let mut selected = current;
                if ui.combo_simple_string(id, &mut selected, driver_choices) {
                    if let Some(choice) = driver_choices.get(selected) {
                        modal.fields[index].1 = choice.clone();
                    }
                }
            }
            (FormKind::NewContainer, 3) if !runner_choices.is_empty() => {
                let labels: Vec<String> = runner_choices
                    .iter()
                    .map(|(label, _)| label.clone())
                    .collect();
                let current = runner_choices
                    .iter()
                    .position(|(_, value)| value == &modal.fields[index].1)
                    .unwrap_or(0);
                let mut selected = current;
                if ui.combo_simple_string(id, &mut selected, &labels) {
                    if let Some((_, value)) = runner_choices.get(selected) {
                        modal.fields[index].1 = value.clone();
                    }
                }
            }
            _ => {
                ui.input_text(id, &mut modal.fields[index].1).build();
            }
        }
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
