//! Avionics dark theme: hex constants, style application and small widgets.

use imgui::{Context, StyleColor as Color, Ui};

/// #0B0E14
pub const BG: [f32; 4] = [0.043_137_255, 0.054_901_961, 0.078_431_373, 1.0];
/// #121721
pub const PANEL: [f32; 4] = [0.070_588_235, 0.090_196_078, 0.129_411_765, 1.0];
/// #00E5FF
pub const ACCENT: [f32; 4] = [0.0, 0.898_039_216, 1.0, 1.0];
/// #FFB300
pub const WARN: [f32; 4] = [1.0, 0.701_960_784, 0.0, 1.0];
/// #33E68C
pub const OK: [f32; 4] = [0.2, 0.901_960_784, 0.549_019_608, 1.0];
/// #FF5A5A
pub const DANGER: [f32; 4] = [1.0, 0.352_941_176, 0.352_941_176, 1.0];
/// #E6EDF3
pub const TEXT: [f32; 4] = [0.901_960_784, 0.929_411_765, 0.952_941_176, 1.0];
/// #7A8A9A
pub const MUTED: [f32; 4] = [0.478_431_373, 0.541_176_471, 0.603_921_569, 1.0];

/// Apply the avionics dark style to an imgui context.
#[cfg_attr(not(feature = "sdl2"), allow(dead_code))]
pub fn apply(ctx: &mut Context) {
    let style = ctx.style_mut();
    style.use_dark_colors();

    style.alpha = 1.0;
    style.disabled_alpha = 0.55;

    style.window_rounding = 4.0;
    style.child_rounding = 4.0;
    style.popup_rounding = 4.0;
    style.frame_rounding = 3.0;
    style.grab_rounding = 3.0;
    style.scrollbar_rounding = 3.0;
    style.tab_rounding = 3.0;

    style.window_padding = [8.0, 6.0];
    style.frame_padding = [5.0, 3.0];
    style.item_spacing = [6.0, 4.0];
    style.item_inner_spacing = [4.0, 3.0];

    style.scrollbar_size = 10.0;
    style.grab_min_size = 8.0;

    style.window_border_size = 1.0;
    style.frame_border_size = 1.0;
    style.child_border_size = 1.0;
    style.popup_border_size = 1.0;
    style.tab_border_size = 1.0;

    style[Color::Text] = TEXT;
    style[Color::TextDisabled] = MUTED;
    style[Color::WindowBg] = alpha(BG, 0.97);
    style[Color::ChildBg] = alpha(PANEL, 0.92);
    style[Color::PopupBg] = alpha(PANEL, 0.98);
    style[Color::Border] = alpha(ACCENT, 0.22);
    style[Color::BorderShadow] = [0.0, 0.0, 0.0, 0.0];

    style[Color::FrameBg] = mix(BG, PANEL, 0.75);
    style[Color::FrameBgHovered] = mix(PANEL, ACCENT, 0.18);
    style[Color::FrameBgActive] = mix(PANEL, ACCENT, 0.30);

    style[Color::TitleBg] = PANEL;
    style[Color::TitleBgActive] = mix(PANEL, ACCENT, 0.10);
    style[Color::TitleBgCollapsed] = PANEL;
    style[Color::MenuBarBg] = PANEL;

    style[Color::ScrollbarBg] = alpha(BG, 0.85);
    style[Color::ScrollbarGrab] = alpha(MUTED, 0.55);
    style[Color::ScrollbarGrabHovered] = alpha(ACCENT, 0.55);
    style[Color::ScrollbarGrabActive] = ACCENT;

    style[Color::CheckMark] = ACCENT;
    style[Color::SliderGrab] = ACCENT;
    style[Color::SliderGrabActive] = OK;

    style[Color::Button] = mix(PANEL, ACCENT, 0.10);
    style[Color::ButtonHovered] = mix(PANEL, ACCENT, 0.26);
    style[Color::ButtonActive] = mix(PANEL, ACCENT, 0.42);

    style[Color::Header] = mix(PANEL, ACCENT, 0.14);
    style[Color::HeaderHovered] = mix(PANEL, ACCENT, 0.28);
    style[Color::HeaderActive] = mix(PANEL, ACCENT, 0.40);

    style[Color::Separator] = alpha(ACCENT, 0.20);
    style[Color::SeparatorHovered] = alpha(ACCENT, 0.45);
    style[Color::SeparatorActive] = alpha(ACCENT, 0.65);

    style[Color::ResizeGrip] = alpha(ACCENT, 0.18);
    style[Color::ResizeGripHovered] = alpha(ACCENT, 0.40);
    style[Color::ResizeGripActive] = alpha(ACCENT, 0.65);

    style[Color::Tab] = mix(PANEL, ACCENT, 0.08);
    style[Color::TabHovered] = mix(PANEL, ACCENT, 0.22);
    style[Color::TabActive] = mix(PANEL, ACCENT, 0.38);
    style[Color::TabUnfocused] = PANEL;
    style[Color::TabUnfocusedActive] = mix(PANEL, ACCENT, 0.18);

    style[Color::PlotLines] = ACCENT;
    style[Color::PlotLinesHovered] = OK;
    style[Color::PlotHistogram] = OK;
    style[Color::PlotHistogramHovered] = ACCENT;

    style[Color::TableHeaderBg] = mix(PANEL, ACCENT, 0.10);
    style[Color::TableBorderStrong] = alpha(ACCENT, 0.30);
    style[Color::TableBorderLight] = alpha(ACCENT, 0.14);
    style[Color::TableRowBg] = [0.0, 0.0, 0.0, 0.0];
    style[Color::TableRowBgAlt] = alpha(ACCENT, 0.04);
    style[Color::TextSelectedBg] = alpha(ACCENT, 0.28);

    style[Color::DragDropTarget] = alpha(WARN, 0.90);
    style[Color::NavHighlight] = alpha(ACCENT, 0.60);
    style[Color::NavWindowingHighlight] = alpha(ACCENT, 0.80);
    style[Color::NavWindowingDimBg] = [0.0, 0.0, 0.0, 0.35];
    style[Color::ModalWindowDimBg] = [0.0, 0.0, 0.0, 0.55];
}

/// Accent heading with a leading glyph and a separator underneath.
pub fn heading(ui: &Ui, text: &str) {
    ui.text_colored(ACCENT, format!("> {text}"));
    ui.separator();
}

/// Amber section marker without a separator.
pub fn section(ui: &Ui, text: &str) {
    ui.text_colored(WARN, format!("* {text}"));
}

/// Small inline chip. The marker and text dim when inactive.
pub fn chip(ui: &Ui, label: &str, active: bool, color: [f32; 4]) {
    let tint = if active { color } else { MUTED };
    let marker = if active { "*" } else { "-" };
    ui.text_colored(tint, format!("{marker} {label}"));
}

/// Checkbox row; returns true when the value was edited.
#[allow(dead_code)]
pub fn toggle_row(ui: &Ui, label: &str, value: &mut bool) -> bool {
    ui.checkbox(label, value)
}

/// u8 slider with an explicit range.
#[allow(dead_code)]
pub fn slider_u8(ui: &Ui, label: &str, value: &mut u8, min: u8, max: u8) -> bool {
    ui.slider(label, min, max, value)
}

/// u32 slider with an explicit range.
#[allow(dead_code)]
pub fn slider_u32(ui: &Ui, label: &str, value: &mut u32, min: u32, max: u32) -> bool {
    ui.slider(label, min, max, value)
}

fn alpha(color: [f32; 4], alpha: f32) -> [f32; 4] {
    [color[0], color[1], color[2], alpha]
}

fn mix(from: [f32; 4], to: [f32; 4], amount: f32) -> [f32; 4] {
    let lerp = |a: f32, b: f32| a + (b - a) * amount;
    [
        lerp(from[0], to[0]),
        lerp(from[1], to[1]),
        lerp(from[2], to[2]),
        lerp(from[3], to[3]),
    ]
}
