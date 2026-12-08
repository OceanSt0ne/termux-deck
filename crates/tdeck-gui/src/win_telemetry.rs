//! Avionics window: live log view and read-only system monitor.

use std::time::{SystemTime, UNIX_EPOCH};

use imgui::{Condition, ProgressBar, StyleColor, Ui, WindowFlags};

use crate::state::{GuiState, LogFilter};
use crate::theme;

pub fn draw(ui: &Ui, state: &mut GuiState) {
    let download_progress = state.download_progress.clone();
    ui.window("Avionics Telemetry - Live Logs & System Monitor")
        .position([804.0, 512.0], Condition::FirstUseEver)
        .size([620.0, 430.0], Condition::FirstUseEver)
        .flags(WindowFlags::NO_SAVED_SETTINGS)
        .build(|| {
            theme::heading(ui, "LIVE LOG");

            for (index, filter) in LogFilter::ALL.iter().enumerate() {
                let selected = state.log_filter == *filter;
                if ui
                    .selectable_config(filter.label())
                    .selected(selected)
                    .build()
                {
                    state.log_filter = *filter;
                }
                if index + 1 < LogFilter::ALL.len() {
                    ui.same_line();
                }
            }

            let lines: Vec<(String, LogFilter)> = state
                .filtered_log()
                .iter()
                .take(200)
                .map(|line| ((*line).to_string(), classify(line)))
                .collect();

            if let Some(progress) = download_progress.as_ref() {
                crate::theme::download_progress_bar(ui, progress);
            }

            ui.child_window("##telemetry-log")
                .size([0.0, 190.0])
                .border(true)
                .build(|| {
                    if lines.is_empty() {
                        ui.text_disabled("No matching log lines");
                    }
                    for (line, filter) in &lines {
                        match filter {
                            LogFilter::Error => ui.text_colored(theme::DANGER, line),
                            LogFilter::Warn => ui.text_colored(theme::WARN, line),
                            _ => ui.text_colored(theme::MUTED, line),
                        }
                    }
                });

            draw_containers(ui, state);
            ui.separator();
            draw_system(ui, state);

            if ui.button("Refresh") {
                state.refresh_telemetry();
            }
            ui.same_line();
            if ui.button("KILL ALL WINE") {
                state.kill_all_wine();
            }
            if !state.kill_status.is_empty() {
                let _muted = ui.push_style_color(StyleColor::Text, theme::MUTED);
                ui.text_wrapped(&state.kill_status);
            }
            ui.text_wrapped(&state.status);
        });
}

fn classify(line: &str) -> LogFilter {
    if LogFilter::Error.matches(line) {
        LogFilter::Error
    } else if LogFilter::Warn.matches(line) {
        LogFilter::Warn
    } else {
        LogFilter::Info
    }
}

fn draw_containers(ui: &Ui, state: &GuiState) {
    theme::section(ui, "CONTAINERS");

    let total = state.containers.len();
    if total == 0 {
        ui.text_disabled("No containers");
        return;
    }

    let running = state
        .container_statuses
        .iter()
        .filter(|status| status.running)
        .count();
    ui.text(format!("{running} of {total} running"));

    let mut shown = 0;
    for (index, container) in state.containers.iter().enumerate() {
        if shown >= 4 {
            break;
        }
        if !state.container_status(index).running {
            continue;
        }
        ui.same_line();
        theme::chip(ui, &container.name, true, theme::OK);
        shown += 1;
    }

    if running == 0 {
        ui.text_disabled("no Wine container running");
    }
}

fn draw_system(ui: &Ui, state: &GuiState) {
    theme::section(ui, "SYSTEM");

    let snapshot = &state.telemetry;
    let percent = snapshot.memory_used_percent();
    let used_mb = snapshot.mem_used_kb / 1024;
    let total_mb = snapshot.mem_total_kb / 1024;

    ui.text_disabled("RAM");
    ui.same_line();
    ProgressBar::new(f32::from(percent) / 100.0)
        .size([260.0, 14.0])
        .overlay_text(format!("{used_mb}/{total_mb} MB | {percent}%"))
        .build(ui);

    let cpu_mhz = snapshot.cpu_avg_mhz();
    if cpu_mhz == 0 {
        ui.text("CPU n/a");
    } else {
        ui.text(format!("CPU {cpu_mhz} MHz"));
    }

    let gpu = snapshot
        .gpu_freq_mhz
        .map(|mhz| format!("{mhz} MHz"))
        .unwrap_or_else(|| "n/a".to_string());
    ui.text(format!("GPU {gpu}"));

    let secs = snapshot.uptime_secs;
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    ui.text(format!("Uptime {hours}h {minutes}m {seconds}s"));
    ui.text(format!(
        "Wine processes {} | box64 {}",
        snapshot.wine_processes, snapshot.box64_processes
    ));

    if snapshot.timestamp_unix > 0 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let age = now.saturating_sub(snapshot.timestamp_unix);
        ui.text_disabled(format!("snapshot {age}s old"));
    }
}
