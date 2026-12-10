//! Fixed top bar: brand, Lazarus component palette, layout preset and live telemetry.

use imgui::{Condition, StyleColor, StyleVar, Ui, WindowFlags};

use crate::state::{GuiState, LayoutPreset, WindowKind};
use crate::theme;

/// Palette entries in display order: `(kind, short label)`.
const PALETTE: [(WindowKind, &str); 5] = [
    (WindowKind::Library, "Quick Test"),
    (WindowKind::Hangar, "Containers"),
    (WindowKind::ModMenu, "Drivers"),
    (WindowKind::EngineRoom, "Advanced"),
    (WindowKind::Telemetry, "Logs"),
];

/// Draw the fixed 48 px top bar. Call from the frame loop after the theme is applied.
pub fn draw(ui: &Ui, state: &mut crate::state::GuiState) {
    let width = ui.io().display_size[0].max(1.0);

    // Tighten this window only; the rest of the UI keeps the theme spacing.
    let _padding = ui.push_style_var(StyleVar::WindowPadding([6.0, 3.0]));
    let _spacing = ui.push_style_var(StyleVar::ItemSpacing([6.0, 2.0]));
    let _frame = ui.push_style_var(StyleVar::FramePadding([6.0, 2.0]));

    ui.window("##topbar")
        .position([0.0, 0.0], Condition::Always)
        .size([width, 48.0], Condition::Always)
        .flags(
            WindowFlags::NO_TITLE_BAR
                | WindowFlags::NO_RESIZE
                | WindowFlags::NO_MOVE
                | WindowFlags::NO_SCROLLBAR
                | WindowFlags::NO_SAVED_SETTINGS,
        )
        .build(|| {
            draw_brand_row(ui, state);
            draw_palette_row(ui, state);
        });
}

fn draw_brand_row(ui: &Ui, state: &mut GuiState) {
    ui.text_colored(theme::ACCENT, "TERMUXDECK");
    ui.same_line();
    theme::chip(ui, state.session.mode.label(), true, theme::ACCENT);
    ui.same_line();
    ui.text_colored(
        theme::MUTED,
        format!(
            "{} games | {} containers | {} drivers",
            state.games.len(),
            state.containers.len(),
            state.drivers.len()
        ),
    );

    ui.same_line();
    let running = state
        .container_statuses
        .iter()
        .filter(|status| status.running)
        .count();
    theme::chip(
        ui,
        &format!("{running} running"),
        running > 0,
        theme::ACCENT,
    );

    ui.same_line();
    ui.text_colored(theme::MUTED, "|");
    ui.same_line();
    ui.text_colored(theme::MUTED, "LAYOUT");
    ui.same_line();

    let presets = LayoutPreset::ALL;
    let labels: Vec<&str> = presets.iter().map(|preset| preset.label()).collect();
    let mut current = presets
        .iter()
        .position(|preset| *preset == state.layout)
        .unwrap_or(0);
    ui.set_next_item_width(160.0);
    if ui.combo_simple_string("##layout", &mut current, &labels) {
        if let Some(preset) = presets.get(current) {
            state.apply_layout(*preset);
        }
    }

    ui.same_line();
    let clicked = {
        let _text = ui.push_style_color(StyleColor::Text, theme::DANGER);
        let _fill = ui.push_style_color(StyleColor::Button, [0.26, 0.08, 0.09, 1.0]);
        let _hover = ui.push_style_color(StyleColor::ButtonHovered, [0.38, 0.12, 0.13, 1.0]);
        let _active = ui.push_style_color(StyleColor::ButtonActive, [0.48, 0.16, 0.17, 1.0]);
        ui.button("KILL ALL WINE")
    };
    if clicked {
        state.kill_all_wine();
    }

    if !state.kill_status.is_empty() {
        ui.same_line();
        ui.text_colored(theme::DANGER, short_status(&state.kill_status));
    }
}

/// Bound the kill summary so a long failure list cannot widen the brand row.
fn short_status(status: &str) -> String {
    const MAX_CHARS: usize = 60;
    let mut chars = status.chars();
    let short: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{short}...")
    } else {
        short
    }
}

fn draw_palette_row(ui: &Ui, state: &mut GuiState) {
    for (index, (kind, label)) in PALETTE.iter().enumerate() {
        palette_toggle(ui, state, *kind, label, index + 1);
        if index + 1 < PALETTE.len() {
            ui.same_line();
        }
    }

    ui.same_line();
    ui.text_colored(theme::MUTED, "|");
    ui.same_line();

    let memory = state.telemetry.memory_used_percent();
    let memory_color = if memory >= 85 {
        theme::DANGER
    } else if memory >= 65 {
        theme::WARN
    } else {
        theme::OK
    };
    theme::chip(ui, &format!("RAM {memory}%"), true, memory_color);
    ui.same_line();
    theme::chip(
        ui,
        &format!("CPU {} MHz", state.telemetry.cpu_avg_mhz()),
        true,
        theme::TEXT,
    );
    ui.same_line();
    match state.telemetry.gpu_freq_mhz {
        Some(mhz) => theme::chip(ui, &format!("GPU {mhz} MHz"), true, theme::ACCENT),
        None => theme::chip(ui, "GPU --", false, theme::MUTED),
    }
    ui.same_line();
    theme::chip(
        ui,
        &format!("WINE {}", state.telemetry.wine_processes),
        state.telemetry.wine_processes > 0,
        theme::WARN,
    );
    ui.same_line();
    theme::chip(
        ui,
        &format!("BOX64 {}", state.telemetry.box64_processes),
        state.telemetry.box64_processes > 0,
        theme::OK,
    );
}

fn palette_toggle(ui: &Ui, state: &mut GuiState, kind: WindowKind, label: &str, number: usize) {
    let active = state.windows.get(kind);
    let text = if active { theme::ACCENT } else { theme::MUTED };
    let fill = if active {
        [0.0, 0.30, 0.36, 1.0]
    } else {
        [0.08, 0.10, 0.14, 1.0]
    };
    let button = format!("[{number}] {label} ##palette{number}");

    let clicked = {
        let _text = ui.push_style_color(StyleColor::Text, text);
        let _fill = ui.push_style_color(StyleColor::Button, fill);
        ui.button(&button)
    };
    if clicked {
        state.toggle_window(kind);
    }
}
