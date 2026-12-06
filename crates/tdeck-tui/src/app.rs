//! Mutable state of the terminal launcher.

use std::process::ExitStatus;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use tdeck_core::config::{load_games_report, save_game};
use tdeck_core::containers::scan_containers;
use tdeck_core::drivers::scan_drivers;
use tdeck_core::launch::launch_game;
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

/// Messages from the launch worker thread.
#[derive(Debug)]
pub enum LaunchEvent {
    Log(String),
    Finished(std::result::Result<ExitStatus, String>),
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
    pub launching: bool,
    launch_rx: Option<Receiver<LaunchEvent>>,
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
            launching: false,
            launch_rx: None,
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

    /// Start the selected game on a worker thread; logs stream into the UI.
    pub fn request_launch(&mut self) {
        if self.launching {
            self.status = "a game is already running".to_string();
            return;
        }
        let Some(game) = self.selected_game() else {
            self.status = "nothing to launch".to_string();
            return;
        };
        let game_id = game.id.clone();
        let title = game.title.clone();
        let paths = self.paths.clone();
        let session = self.session.clone();
        let (tx, rx) = mpsc::channel();

        self.log(format!("── launching {title} ({game_id}) ──"));
        self.tab = Tab::Logs;
        self.launching = true;
        self.status = format!("running {title}");
        self.launch_rx = Some(rx);

        std::thread::spawn(move || {
            let result = {
                let tx = tx.clone();
                let mut log = move |line: &str| {
                    let _ = tx.send(LaunchEvent::Log(line.to_string()));
                };
                launch_game(&paths, &game_id, &session, &mut log).map_err(|e| e.to_string())
            };
            let _ = tx.send(LaunchEvent::Finished(result));
        });
    }

    /// Drain worker messages. Call once per UI tick.
    pub fn poll_launch(&mut self) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = self.launch_rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(event) => events.push(event),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let mut finished = false;
        for event in events {
            match event {
                LaunchEvent::Log(line) => self.push_log(line),
                LaunchEvent::Finished(result) => {
                    finished = true;
                    self.launching = false;
                    match result {
                        Ok(status) if status.success() => {
                            self.status = "game exited".to_string();
                            self.push_log("game exited cleanly".to_string());
                        }
                        Ok(status) => {
                            self.status = format!("game exited with {status}");
                            self.push_log(format!("game exited with {status}"));
                        }
                        Err(err) => {
                            self.status = "launch failed — see Logs".to_string();
                            self.push_log(format!("launch failed: {err}"));
                        }
                    }
                }
            }
        }

        if finished || disconnected {
            self.launch_rx = None;
            if disconnected && !finished {
                self.launching = false;
                self.push_log("launch worker stopped unexpectedly".to_string());
            }
        }
    }

    pub fn cycle_driver(&mut self, forward: bool) {
        let Some(game) = self.selected_game() else {
            return;
        };
        if self.drivers.is_empty() {
            self.status = "no drivers imported yet (tdeck import-driver)".to_string();
            return;
        }
        let current = game.driver.clone();
        let names: Vec<String> = self.drivers.iter().map(|d| d.name.clone()).collect();
        let next = step(&names, &current, forward);
        self.apply_driver(&next);
    }

    pub fn cycle_container(&mut self, forward: bool) {
        let Some(game) = self.selected_game() else {
            return;
        };
        if self.containers.is_empty() {
            self.status = "no containers yet (tdeck init creates 'default')".to_string();
            return;
        }
        let current = game.container.clone();
        let names: Vec<String> = self
            .containers
            .iter()
            .map(|c| c.name.clone())
            .collect();
        let next = step(&names, &current, forward);
        self.apply_container(&next);
    }

    fn apply_driver(&mut self, driver: &str) {
        if self.selected >= self.games.len() {
            return;
        }
        let title = self.games[self.selected].title.clone();
        self.games[self.selected].driver = driver.to_string();
        let saved = save_game(&self.paths.games_dir(), &self.games[self.selected]);
        match saved {
            Ok(_) => {
                self.status = format!("{title} → driver {driver}");
                self.push_log(format!("{title}: driver set to {driver}"));
            }
            Err(err) => {
                self.status = format!("could not save profile: {err}");
                self.push_log(format!("could not save profile: {err}"));
            }
        }
    }

    fn apply_container(&mut self, container: &str) {
        if self.selected >= self.games.len() {
            return;
        }
        let title = self.games[self.selected].title.clone();
        self.games[self.selected].container = container.to_string();
        let saved = save_game(&self.paths.games_dir(), &self.games[self.selected]);
        match saved {
            Ok(_) => {
                self.status = format!("{title} → container {container}");
                self.push_log(format!("{title}: container set to {container}"));
                self.containers = scan_containers(&self.paths, &self.games);
            }
            Err(err) => {
                self.status = format!("could not save profile: {err}");
                self.push_log(format!("could not save profile: {err}"));
            }
        }
    }

    pub fn log(&mut self, line: impl Into<String>) {
        self.push_log(line.into());
    }

    fn push_log(&mut self, line: String) {
        self.log.push(line);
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

/// Next/previous entry in a name list, starting at the first when unknown.
fn step(names: &[String], current: &str, forward: bool) -> String {
    let count = names.len();
    let index = names.iter().position(|n| n == current);
    let next = match index {
        Some(i) if forward => (i + 1) % count,
        Some(i) => (i + count - 1) % count,
        None => 0,
    };
    names[next].clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tdeck_core::config::load_games_report;
    use tdeck_core::containers::create_container;
    use tdeck_core::{GameConfig, WineArch};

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

    fn add_driver(app: &App, name: &str) {
        let dir = app.paths.drivers_dir().join(name);
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::write(dir.join("lib/libvulkan_freedreno.so"), b"ELF").unwrap();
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
    fn launching_without_components_reports_in_logs() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        app.request_launch();
        assert!(app.launching);
        assert_eq!(app.tab, Tab::Logs);

        let deadline = Instant::now() + Duration::from_secs(5);
        while app.launching && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            app.poll_launch();
        }
        assert!(!app.launching, "worker did not finish");
        assert!(app.log.iter().any(|line| line.contains("driver")));
        assert!(app.status.contains("failed"));
    }

    #[test]
    fn cycling_driver_persists_the_profile() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        add_driver(&app, "turnip");
        add_driver(&app, "swrast");
        app.drivers = scan_drivers(&app.paths.drivers_dir());
        assert_eq!(app.drivers.len(), 2);

        app.games[0].driver = "turnip".into();
        save_game(&app.paths.games_dir(), &app.games[0]).unwrap();
        app.cycle_driver(true);
        assert_eq!(app.games[0].driver, "swrast");

        let (games, _) = load_games_report(&app.paths.games_dir());
        assert_eq!(games[0].driver, "swrast");
    }

    #[test]
    fn cycling_container_persists_and_refreshes_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let mut game = GameConfig::sample("demo");
        game.container = "one".into();
        save_game(&paths.games_dir(), &game).unwrap();
        create_container(&paths, "one", WineArch::Win64).unwrap();
        create_container(&paths, "two", WineArch::Win64).unwrap();
        let mut app = App::new(paths).unwrap();

        app.cycle_container(true);
        assert_ne!(app.games[0].container, "one");
        let (games, _) = load_games_report(&app.paths.games_dir());
        assert_eq!(games[0].container, "two");
        assert!(app.containers.iter().any(|c| c.name == "two" && c.game_count == 1));
    }

    #[test]
    fn cycling_without_components_is_a_status_message() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        app.cycle_driver(true);
        assert!(app.status.contains("no drivers"));
        app.cycle_container(true);
        assert!(app.status.contains("no containers"));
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
