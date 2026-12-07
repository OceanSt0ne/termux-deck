//! Avionics dark theme: hex constants, style application and small widgets.

use imgui::{Context, ProgressBar, StyleColor as Color, StyleVar, Ui};
use tdeck_core::hub::DownloadProgress;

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

/// Human-readable text for one [`DownloadProgress`] update.
pub(crate) fn format_download_progress(progress: &DownloadProgress) -> String {
    let item = progress.item_name.trim();
    let item = if item.is_empty() { "download" } else { item };
    match progress.stage.as_str() {
        "Downloading" | "" => format_downloading(item, progress),
        "Extracting" => format!("Extracting {item}..."),
        "Compiling Box64 (CMake)" => format!("Compiling Box64 (CMake) {item}..."),
        "Done" => format_done(item, progress),
        stage => format!("{stage} {item}..."),
    }
}

/// Cyan progress bar with a visible frame and overlay text.
pub(crate) fn download_progress_bar(ui: &Ui, progress: &DownloadProgress) {
    let width = ui.content_region_avail()[0].max(120.0);
    let _fill = ui.push_style_color(Color::PlotHistogram, ACCENT);
    let _bg = ui.push_style_color(Color::FrameBg, mix(BG, PANEL, 0.75));
    let _border = ui.push_style_color(Color::Border, alpha(ACCENT, 0.45));
    let _text = ui.push_style_color(Color::Text, TEXT);
    let _frame = ui.push_style_var(StyleVar::FrameBorderSize(1.0));
    ProgressBar::new(progress_fraction(progress))
        .size([width, 18.0])
        .overlay_text(format_download_progress(progress))
        .build(ui);
}

fn format_downloading(item: &str, progress: &DownloadProgress) -> String {
    match progress.total_bytes.filter(|total| *total > 0) {
        Some(total) => {
            let percent = progress
                .percent
                .filter(|value| value.is_finite())
                .map(|value| value.clamp(0.0, 100.0))
                .unwrap_or_else(|| {
                    (progress.downloaded_bytes as f64 / total as f64 * 100.0) as f32
                });
            let speed = if progress.speed_bps > 0 {
                format!(" @ {}/s", format_size(progress.speed_bps))
            } else {
                String::new()
            };
            format!(
                "Downloading {item}: {percent:.0}% ({}{speed})",
                format_size_pair(progress.downloaded_bytes, total)
            )
        }
        None => format!(
            "Downloading {item}: {} downloaded...",
            format_size(progress.downloaded_bytes)
        ),
    }
}

fn format_done(item: &str, progress: &DownloadProgress) -> String {
    match progress.total_bytes.filter(|total| *total > 0) {
        Some(total) => format!(
            "Done {item}: 100% ({})",
            format_size_pair(progress.downloaded_bytes, total)
        ),
        None => format!("Done {item}: {}", format_size(progress.downloaded_bytes)),
    }
}

fn progress_fraction(progress: &DownloadProgress) -> f32 {
    if progress.stage.eq_ignore_ascii_case("done") {
        return 1.0;
    }
    let fraction = progress
        .percent
        .filter(|value| value.is_finite())
        .map(|value| value / 100.0)
        .or_else(|| {
            progress
                .total_bytes
                .filter(|total| *total > 0)
                .map(|total| progress.downloaded_bytes as f32 / total as f32)
        });
    fraction.unwrap_or(0.0).clamp(0.0, 1.0)
}

fn format_size(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn format_size_pair(downloaded: u64, total: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if total as f64 >= MIB {
        format!(
            "{:.1} / {:.1} MB",
            downloaded as f64 / MIB,
            total as f64 / MIB
        )
    } else if total >= 1024 {
        format!(
            "{:.1} / {:.1} KB",
            downloaded as f64 / 1024.0,
            total as f64 / 1024.0
        )
    } else {
        format!("{downloaded} / {total} B")
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(
        item: &str,
        stage: &str,
        percent: Option<f32>,
        downloaded: u64,
        total: Option<u64>,
        speed: u64,
    ) -> DownloadProgress {
        DownloadProgress {
            item_name: item.to_string(),
            stage: stage.to_string(),
            percent,
            downloaded_bytes: downloaded,
            total_bytes: total,
            speed_bps: speed,
        }
    }

    #[test]
    fn formats_a_download_with_total_and_speed() {
        let mib = 1024 * 1024;
        let progress = progress(
            "purple-turnip",
            "Downloading",
            Some(78.0),
            (12.4 * mib as f64) as u64,
            Some((15.8 * mib as f64) as u64),
            (3.1 * mib as f64) as u64,
        );
        assert_eq!(
            format_download_progress(&progress),
            "Downloading purple-turnip: 78% (12.4 / 15.8 MB @ 3.1 MB/s)"
        );
    }

    #[test]
    fn formats_an_unknown_total_and_small_sizes() {
        let mib = 1024 * 1024;
        let unknown = progress(
            "purple-turnip",
            "Downloading",
            None,
            (42.1 * mib as f64) as u64,
            None,
            0,
        );
        assert_eq!(
            format_download_progress(&unknown),
            "Downloading purple-turnip: 42.1 MB downloaded..."
        );

        let empty = progress("tiny", "Downloading", None, 0, None, 0);
        assert_eq!(
            format_download_progress(&empty),
            "Downloading tiny: 0 B downloaded..."
        );

        let kilobytes = progress("tiny", "Downloading", None, 2048, Some(4096), 0);
        assert_eq!(
            format_download_progress(&kilobytes),
            "Downloading tiny: 50% (2.0 / 4.0 KB)"
        );
    }

    #[test]
    fn formats_extract_compile_and_done_stages() {
        let extract = progress("wine-builds-11.23", "Extracting", None, 0, None, 0);
        assert_eq!(
            format_download_progress(&extract),
            "Extracting wine-builds-11.23..."
        );

        let compile = progress("box64-v0.4.4", "Compiling Box64 (CMake)", None, 0, None, 0);
        assert_eq!(
            format_download_progress(&compile),
            "Compiling Box64 (CMake) box64-v0.4.4..."
        );

        let mib = 1024 * 1024;
        let done = progress(
            "purple-turnip",
            "Done",
            Some(100.0),
            (15.8 * mib as f64) as u64,
            Some((15.8 * mib as f64) as u64),
            0,
        );
        assert_eq!(
            format_download_progress(&done),
            "Done purple-turnip: 100% (15.8 / 15.8 MB)"
        );
    }
}
