//! Mutable state of the terminal launcher.

use tdeck_core::config::load_games_report;
use tdeck_core::containers::scan_containers;
use tdeck_core::drivers::scan_drivers;
use tdeck_core::session::{detect, SessionInfo};
use tdeck_core::{DeckPaths, DriverProfile, GameConfig, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Library,
    Logs,
}

impl Tab {
    pub fn title(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::Logs => "Logs",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Library => Self::Logs,
            Self::Logs => Self::Library,
        }
    }
}

pub struct App {
    pub paths: DeckPaths,
    pub session: SessionInfo,
    pub games: Vec<GameConfig>,
    pub selected: usize,
    pub drivers: Vec<DriverProfile>,
    pub containers: Vec<tdeck_core::ContainerInfo>,
    pub tab: Tab,
    pub should_quit: bool,
    pub log: Vec<String>,
    pub errors: Vec<String>,
    pub status: String,
}

impl App {
    pub fn new(paths: DeckPaths) -> Result<Self> {
        paths.ensure_layout()?;
        let session = detect();
        let (games, errors) = load_games_report(&paths.games_dir());
        let drivers = scan_drivers(&paths.drivers_dir());
        let containers = scan_containers(&paths, &games);

        let mut log = vec![format!(
            "TermuxDeck {} — session: {}",
            tdeck_core::VERSION,
            session.mode
        )];
        for (path, err) in &errors {
            log.push(format!("profile error in {}: {err}", path.display()));
        }
        if games.is_empty() {
            log.push(format!(
                "no games in {}; drop a .toml profile there",
                paths.games_dir().display()
            ));
        }

        let mut app = Self {
            paths,
            session,
            games,
            selected: 0,
            drivers,
            containers,
            tab: Tab::Library,
            should_quit: false,
            log,
            errors: errors
                .iter()
                .map(|(path, err)| format!("{}: {err}", path.display()))
                .collect(),
            status: String::new(),
        };
        app.clamp_selection();
        Ok(app)
    }

    pub fn selected_game(&self) -> Option<&GameConfig> {
        self.games.get(self.selected)
    }

    pub fn select_next(&mut self) {
        if !self.games.is_empty() {
            self.selected = (self.selected + 1).min(self.games.len() - 1);
        }
    }

    pub fn select_previous(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn next_tab(&mut self) {
        self.tab = self.tab.next();
    }

    pub fn previous_tab(&mut self) {
        self.tab = match self.tab {
            Tab::Library => Tab::Logs,
            Tab::Logs => Tab::Library,
        };
    }

    pub fn request_launch(&mut self) {
        if let Some(game) = self.selected_game() {
            self.status = format!("launching {} is wired up next", game.title);
        } else {
            self.status = "nothing to launch".to_string();
        }
    }

    pub fn log(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
        if self.log.len() > 2000 {
            self.log.drain(..500);
        }
    }

    fn clamp_selection(&mut self) {
        if self.games.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.games.len() - 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tdeck_core::config::save_game;
    use tdeck_core::GameConfig;

    fn app_with_games(names: &[&str]) -> (tempfile::TempDir, App) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        for name in names {
            let mut game = GameConfig::sample(name);
            game.title = name.to_uppercase();
            save_game(&paths.games_dir(), &game).unwrap();
        }
        let app = App::new(paths).unwrap();
        (tmp, app)
    }

    #[test]
    fn selection_clamps_at_both_ends() {
        let (_tmp, mut app) = app_with_games(&["a", "b"]);
        assert_eq!(app.selected, 0);
        app.select_previous();
        assert_eq!(app.selected, 0);
        app.select_next();
        app.select_next();
        app.select_next();
        assert_eq!(app.selected, 1);
        assert_eq!(app.selected_game().unwrap().id, "b");
    }

    #[test]
    fn tabs_cycle_in_both_directions() {
        let (_tmp, mut app) = app_with_games(&["a"]);
        assert_eq!(app.tab, Tab::Library);
        app.next_tab();
        assert_eq!(app.tab, Tab::Logs);
        app.next_tab();
        assert_eq!(app.tab, Tab::Library);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Logs);
    }

    #[test]
    fn empty_library_is_navigable() {
        let (_tmp, mut app) = app_with_games(&[]);
        assert!(app.selected_game().is_none());
        app.select_next();
        app.select_previous();
        app.request_launch();
        assert_eq!(app.status, "nothing to launch");
        assert!(!app.log.is_empty());
    }

    #[test]
    fn launch_request_names_the_game() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        app.request_launch();
        assert!(app.status.contains("DEMO"));
    }

    #[test]
    fn log_is_bounded() {
        let (_tmp, mut app) = app_with_games(&[]);
        for i in 0..2200 {
            app.log(format!("line {i}"));
        }
        assert!(app.log.len() <= 2000);
    }
}
