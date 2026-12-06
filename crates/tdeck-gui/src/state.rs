//! State shared by the imgui window and the launch worker.

use std::process::ExitStatus;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use tdeck_core::config::{load_games_report, save_game};
use tdeck_core::containers::scan_containers;
use tdeck_core::drivers::scan_drivers;
use tdeck_core::dxvk::scan_dxvk;
use tdeck_core::launch::launch_game;
use tdeck_core::session::{detect, SessionInfo};
use tdeck_core::{DeckPaths, DriverProfile, DxvkProfile, GameConfig, Result};

#[derive(Debug)]
enum LaunchEvent {
    Log(String),
    Finished(std::result::Result<ExitStatus, String>),
}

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
    pub launching: bool,
    launch_rx: Option<Receiver<LaunchEvent>>,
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
            launching: false,
            launch_rx: None,
        })
    }

    pub fn selected_game(&self) -> Option<&GameConfig> {
        self.games.get(self.selected)
    }

    /// Launch the selected profile on a worker thread.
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

    /// Drain worker messages; call once per frame.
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
                LaunchEvent::Log(line) => self.log.push(line),
                LaunchEvent::Finished(result) => {
                    finished = true;
                    self.launching = false;
                    match result {
                        Ok(status) if status.success() => {
                            self.status = "game exited".to_string();
                            self.log.push("game exited cleanly".to_string());
                        }
                        Ok(status) => {
                            self.status = format!("game exited with {status}");
                            self.log.push(format!("game exited with {status}"));
                        }
                        Err(err) => {
                            self.status = "launch failed — see log".to_string();
                            self.log.push(format!("launch failed: {err}"));
                        }
                    }
                }
            }
        }

        if finished || disconnected {
            self.launch_rx = None;
            if disconnected && !finished {
                self.launching = false;
                self.log.push("launch worker stopped unexpectedly".to_string());
            }
        }
        if self.log.len() > 2000 {
            self.log.drain(..500);
        }
    }

    /// Point the selected game at another driver and persist the TOML.
    pub fn set_driver(&mut self, driver: &str) {
        if self.selected >= self.games.len() {
            return;
        }
        let title = self.games[self.selected].title.clone();
        self.games[self.selected].driver = driver.to_string();
        match save_game(&self.paths.games_dir(), &self.games[self.selected]) {
            Ok(_) => {
                self.status = format!("{title} → driver {driver}");
                self.log(format!("{title}: driver set to {driver}"));
            }
            Err(err) => self.status = format!("could not save profile: {err}"),
        }
    }

    pub fn set_container(&mut self, container: &str) {
        if self.selected >= self.games.len() {
            return;
        }
        let title = self.games[self.selected].title.clone();
        self.games[self.selected].container = container.to_string();
        match save_game(&self.paths.games_dir(), &self.games[self.selected]) {
            Ok(_) => {
                self.status = format!("{title} → container {container}");
                self.log(format!("{title}: container set to {container}"));
                self.containers = scan_containers(&self.paths, &self.games);
            }
            Err(err) => self.status = format!("could not save profile: {err}"),
        }
    }

    pub fn set_dxvk(&mut self, dxvk: Option<&str>) {
        if self.selected >= self.games.len() {
            return;
        }
        let title = self.games[self.selected].title.clone();
        self.games[self.selected].dxvk = dxvk.map(str::to_string);
        let shown = dxvk.unwrap_or("none");
        match save_game(&self.paths.games_dir(), &self.games[self.selected]) {
            Ok(_) => {
                self.status = format!("{title} → DXVK {shown}");
                self.log(format!("{title}: DXVK set to {shown}"));
            }
            Err(err) => self.status = format!("could not save profile: {err}"),
        }
    }

    pub fn log(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
        if self.log.len() > 2000 {
            self.log.drain(..500);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tdeck_core::config::load_games_report;
    use tdeck_core::containers::create_container;
    use tdeck_core::{GameConfig, WineArch};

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

    fn add_driver(state: &GuiState, name: &str) {
        let dir = state.paths.drivers_dir().join(name);
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::write(dir.join("lib/libvulkan_freedreno.so"), b"ELF").unwrap();
    }

    #[test]
    fn loads_games_and_selects_the_first() {
        let (_tmp, state) = state_with_games(&["b", "a"]);
        assert_eq!(state.games.len(), 2);
        assert_eq!(state.selected, 0);
        assert!(state.selected_game().is_some());
    }

    #[test]
    fn changing_driver_persists() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        add_driver(&state, "turnip");
        state.set_driver("turnip");
        let (games, _) = load_games_report(&state.paths.games_dir());
        assert_eq!(games[0].driver, "turnip");
    }

    #[test]
    fn changing_dxvk_persists_and_can_be_cleared() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        state.set_dxvk(Some("2.5.3"));
        assert_eq!(state.games[0].dxvk.as_deref(), Some("2.5.3"));
        state.set_dxvk(None);
        assert!(state.games[0].dxvk.is_none());
    }

    #[test]
    fn changing_container_refreshes_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let mut game = GameConfig::sample("demo");
        game.container = "one".into();
        save_game(&paths.games_dir(), &game).unwrap();
        create_container(&paths, "one", WineArch::Win64).unwrap();
        create_container(&paths, "two", WineArch::Win64).unwrap();
        let mut state = GuiState::new(paths).unwrap();

        state.set_container("two");
        let (games, _) = load_games_report(&state.paths.games_dir());
        assert_eq!(games[0].container, "two");
        assert!(state
            .containers
            .iter()
            .any(|c| c.name == "two" && c.game_count == 1));
    }

    #[test]
    fn launch_worker_reports_missing_components() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        state.request_launch();
        assert!(state.launching);
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.launching && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            state.poll_launch();
        }
        assert!(!state.launching);
        assert!(state.log.iter().any(|line| line.contains("driver")));
        assert!(state.status.contains("failed"));
    }

    #[test]
    fn second_launch_is_refused_while_running() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        state.request_launch();
        state.request_launch();
        assert_eq!(state.status, "a game is already running");
    }

    #[test]
    fn log_is_bounded() {
        let (_tmp, mut state) = state_with_games(&[]);
        for i in 0..2200 {
            state.log(format!("line {i}"));
        }
        assert!(state.log.len() <= 2000);
    }
}
