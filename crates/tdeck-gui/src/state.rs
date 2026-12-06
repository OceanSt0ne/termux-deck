//! State shared by the imgui window and the launch worker.

use tdeck_core::config::load_games_report;
use tdeck_core::containers::scan_containers;
use tdeck_core::drivers::scan_drivers;
use tdeck_core::dxvk::scan_dxvk;
use tdeck_core::session::{detect, SessionInfo};
use tdeck_core::{DeckPaths, DriverProfile, DxvkProfile, GameConfig, Result};

pub struct GuiState {
    pub paths: DeckPaths,
    pub session: SessionInfo,
    pub games: Vec<GameConfig>,
    pub selected: usize,
    pub drivers: Vec<DriverProfile>,
    pub containers: Vec<tdeck_core::ContainerInfo>,
    pub dxvk_profiles: Vec<DxvkProfile>,
    pub log: Vec<String>,
    pub status: String,
    pub errors: Vec<String>,
}

impl GuiState {
    pub fn new(paths: DeckPaths) -> Result<Self> {
        paths.ensure_layout()?;
        let session = detect();
        let (games, errors) = load_games_report(&paths.games_dir());
        let drivers = scan_drivers(&paths.drivers_dir());
        let containers = scan_containers(&paths, &games);
        let dxvk_profiles = scan_dxvk(&paths.dxvk_dir());

        let mut log = vec![format!(
            "TermuxDeck {} — {} — {} games",
            tdeck_core::VERSION,
            session.mode,
            games.len()
        )];
        for (path, err) in &errors {
            log.push(format!("profile error in {}: {err}", path.display()));
        }

        Ok(Self {
            paths,
            session,
            games,
            selected: 0,
            drivers,
            containers,
            dxvk_profiles,
            log,
            status: "ready".to_string(),
            errors: errors
                .iter()
                .map(|(path, err)| format!("{}: {err}", path.display()))
                .collect(),
        })
    }

    pub fn selected_game(&self) -> Option<&GameConfig> {
        self.games.get(self.selected)
    }

    pub fn log(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
        if self.log.len() > 2000 {
            self.log.drain(..500);
        }
    }
}
