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

mod state;
mod ui;

#[cfg(feature = "sdl2")]
mod backend_sdl2;

pub use state::{FormKind, FormState, GuiState, GuiTab};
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

    #[test]
    fn loads_games_and_selects_the_first() {
        let (_tmp, state) = state_with_games(&["b", "a"]);
        assert_eq!(state.games.len(), 2);
        assert_eq!(state.selected, 0);
        assert!(state.selected_game().is_some());
    }

    #[test]
    fn ui_frame_renders_without_a_window() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        let mut context = imgui::Context::create();
        context.fonts().build_rgba32_texture();

        for tab in [
            GuiTab::Library,
            GuiTab::Containers,
            GuiTab::Drivers,
            GuiTab::Hub,
        ] {
            state.set_tab(tab);
            context.io_mut().display_size = [1200.0, 800.0];
            {
                let ui = context.frame();
                draw(&ui, &mut state);
            }
            let _draw_data = context.render();
        }

        state.set_tab(GuiTab::Library);
        state.open_modal(FormKind::AddGame);
        context.io_mut().display_size = [1200.0, 800.0];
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

