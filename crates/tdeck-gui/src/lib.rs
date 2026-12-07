//! Native `imgui-rs` frontend for TermuxDeck.
//!
//! The UI is always compiled. The window backend (SDL2 Wayland/X11 + OpenGL
//! ES via `glow`) is feature-gated so a plain `cargo build --release` works
//! without SDL2 installed. Build the real GUI with:
//!
//! ```text
//! pkg install sdl2
//! cargo build --release --features sdl2
//! ```

#![cfg_attr(not(feature = "sdl2"), forbid(unsafe_code))]

mod launch_selectors;
mod state;
mod theme;
mod topbar;
mod ui;
mod win_containers;
mod win_library;
mod win_modmenu;
mod win_telemetry;

#[cfg(feature = "sdl2")]
mod backend_sdl2;

pub use state::{
    FormKind, FormState, GuiState, GuiTab, LayoutPreset, LogFilter, WindowKind, WindowVisibility,
};
pub use ui::draw;

use tdeck_core::{DeckPaths, Error as CoreError};

/// Is this build able to open a native window?
pub const BACKEND_AVAILABLE: bool = cfg!(feature = "sdl2");

#[derive(Debug, thiserror::Error)]
pub enum GuiError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("native GUI backend is not compiled in: {0}")]
    BackendUnavailable(String),
    #[error("GUI backend error: {0}")]
    Backend(String),
    #[error("imgui error: {0}")]
    Imgui(String),
}

pub type Result<T> = std::result::Result<T, GuiError>;

/// Open the native launcher window and run until the user closes it.
pub fn run(paths: DeckPaths) -> Result<()> {
    #[cfg(feature = "sdl2")]
    {
        backend_sdl2::run(paths)
    }
    #[cfg(not(feature = "sdl2"))]
    {
        let _ = paths;
        Err(GuiError::BackendUnavailable(
            "rebuild with --features sdl2 after: pkg install sdl2".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tdeck_core::config::save_game;
    use tdeck_core::GameConfig;

    fn state_with_games(names: &[&str]) -> (tempfile::TempDir, GuiState) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        for name in names {
            save_game(&paths.games_dir(), &GameConfig::sample(name)).unwrap();
        }
        let state = GuiState::new(paths).unwrap();
        (tmp, state)
    }

    /// imgui keeps one active context per process; tests run in parallel.
    fn imgui_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn sample_download_progress() -> tdeck_core::hub::DownloadProgress {
        let mib = 1024 * 1024;
        tdeck_core::hub::DownloadProgress {
            item_name: "purple-turnip".to_string(),
            stage: "Downloading".to_string(),
            percent: Some(78.0),
            downloaded_bytes: 12 * mib,
            total_bytes: Some(16 * mib),
            speed_bps: 3 * mib,
        }
    }

    #[test]
    fn loads_games_and_selects_the_first() {
        let (_tmp, state) = state_with_games(&["b", "a"]);
        assert_eq!(state.games.len(), 2);
        assert_eq!(state.selected, 0);
        assert!(state.selected_game().is_some());
    }

    #[test]
    fn ui_frame_renders_without_a_window() {
        let _guard = imgui_guard();
        let (_tmp, mut state) = state_with_games(&["demo"]);
        state.download_progress = Some(sample_download_progress());
        let mut context = imgui::Context::create();
        context.fonts().build_rgba32_texture();
        context.io_mut().display_size = [1600.0, 900.0];

        // Every cockpit window at once.
        state.apply_layout(LayoutPreset::FullTuning);
        {
            let ui = context.frame();
            draw(&ui, &mut state);
        }
        let _draw_data = context.render();

        // Containers front and centre.
        state.apply_layout(LayoutPreset::ContainersFocus);
        {
            let ui = context.frame();
            draw(&ui, &mut state);
        }
        let _draw_data = context.render();

        // Default cockpit with the Add Game form open.
        state.apply_layout(LayoutPreset::DefaultCockpit);
        state.open_modal(FormKind::AddGame);
        {
            let ui = context.frame();
            draw(&ui, &mut state);
        }
        let _draw_data = context.render();
    }

    #[test]
    fn new_container_modal_renders_dropdowns() {
        let _guard = imgui_guard();
        let (_tmp, mut state) = state_with_games(&["demo"]);
        let mut context = imgui::Context::create();
        context.fonts().build_rgba32_texture();
        context.io_mut().display_size = [1280.0, 720.0];

        state.apply_layout(LayoutPreset::DefaultCockpit);
        state.open_modal(FormKind::NewContainer);
        {
            let ui = context.frame();
            draw(&ui, &mut state);
        }
        let _draw_data = context.render();

        let modal = state.modal.as_ref().expect("modal stays open");
        assert_eq!(modal.fields.len(), 4);
        assert_eq!(modal.fields[2].1, "system");
        assert_eq!(modal.fields[3].1, "system");
    }

    #[test]
    fn hub_modal_renders_the_source_catalog() {
        let _guard = imgui_guard();
        let (_tmp, mut state) = state_with_games(&["demo"]);
        assert!(state
            .hub_sources
            .iter()
            .any(|source| source.name.eq_ignore_ascii_case("purple-turnip")));

        state.select_hub_source("wine-builds");
        state.hub_versions = vec![
            tdeck_core::ReleaseVersion {
                tag: "11.23".to_string(),
                published_at: None,
                assets: vec![tdeck_core::hub::ReleaseAsset {
                    name: "wine-builds-11.23.tar.zst".to_string(),
                    url: "https://example.invalid/wine-builds-11.23.tar.zst".to_string(),
                    size: None,
                }],
            },
            tdeck_core::ReleaseVersion {
                tag: "11.22".to_string(),
                published_at: None,
                assets: Vec::new(),
            },
        ];

        let mut context = imgui::Context::create();
        context.fonts().build_rgba32_texture();
        context.io_mut().display_size = [1280.0, 720.0];
        state.apply_layout(LayoutPreset::DefaultCockpit);
        state.open_modal(FormKind::Hub);
        state.download_progress = Some(sample_download_progress());
        {
            let ui = context.frame();
            draw(&ui, &mut state);
        }
        let _draw_data = context.render();
        assert!(
            state.modal.is_some(),
            "hub modal stays open without a click"
        );
        assert_eq!(state.hub_versions.len(), 2, "version list survives a frame");
    }

    #[test]
    fn ui_frame_toggles_windows_without_panicking() {
        let _guard = imgui_guard();
        let (_tmp, mut state) = state_with_games(&["demo"]);
        let mut context = imgui::Context::create();
        context.fonts().build_rgba32_texture();
        context.io_mut().display_size = [1280.0, 720.0];

        for kind in WindowKind::ALL {
            state.toggle_window(kind);
            {
                let ui = context.frame();
                draw(&ui, &mut state);
            }
            let _draw_data = context.render();
        }

        // Toggle each one back on.
        for kind in WindowKind::ALL {
            state.toggle_window(kind);
        }
        {
            let ui = context.frame();
            draw(&ui, &mut state);
        }
        let _draw_data = context.render();
    }

    #[test]
    fn backend_is_optional_but_reported() {
        // Both builds must answer the question consistently.
        assert_eq!(BACKEND_AVAILABLE, cfg!(feature = "sdl2"));
    }
}
