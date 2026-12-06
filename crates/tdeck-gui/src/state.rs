//! State shared by the imgui window and the launch / task workers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use tdeck_core::bootstrap::auto_bootstrap;
use tdeck_core::config::{
    delete_game, game_path, load_games_report, save_game, save_game_profile,
};
use tdeck_core::containers::{create_container, delete_container, scan_containers};
use tdeck_core::discover::{auto_discover, import_path};
use tdeck_core::drivers::scan_drivers;
use tdeck_core::dxvk::scan_dxvk;
use tdeck_core::hub::{builtin_sources, load_hub, HubClient, HubKind, HubSource};
use tdeck_core::launch::launch_game;
use tdeck_core::runners::scan_runners;
use tdeck_core::session::{detect, SessionInfo};
use tdeck_core::{
    DeckPaths, DriverProfile, DxvkProfile, GameConfig, Result, RunnerKind, WineArch,
};

/// Tabs of the native launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiTab {
    Library,
    Containers,
    Drivers,
    Hub,
}

impl GuiTab {
    pub fn title(self) -> &'static str {
        match self {
            Self::Library => "LIBRARY",
            Self::Containers => "CONTAINERS",
            Self::Drivers => "DRIVERS & RUNNERS",
            Self::Hub => "REMOTE HUB",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Library => Self::Containers,
            Self::Containers => Self::Drivers,
            Self::Drivers => Self::Hub,
            Self::Hub => Self::Library,
        }
    }
}

/// What a modal form is going to do on submit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    AddGame,
    NewContainer,
    Import,
    Hub,
    EditGame,
}

/// Editable contents of one modal form.
#[derive(Debug, Clone)]
pub struct FormState {
    pub kind: FormKind,
    pub title: String,
    /// `(label, value)` pairs rendered as text inputs.
    pub fields: Vec<(String, String)>,
    /// Static guidance shown under the fields.
    pub hints: Vec<String>,
    pub error: Option<String>,
}

impl FormState {
    fn new(
        kind: FormKind,
        title: impl Into<String>,
        fields: Vec<(String, String)>,
        hints: Vec<String>,
    ) -> Self {
        Self {
            kind,
            title: title.into(),
            fields,
            hints,
            error: None,
        }
    }

    fn value(&self, index: usize) -> String {
        self.fields
            .get(index)
            .map(|(_, value)| value.trim().to_string())
            .unwrap_or_default()
    }
}

#[derive(Debug)]
enum LaunchEvent {
    Log(String),
    Finished(std::result::Result<ExitStatus, String>),
}

#[derive(Debug)]
enum TaskEvent {
    Log(String),
    Done(std::result::Result<String, String>),
}

pub struct GuiState {
    pub paths: DeckPaths,
    pub session: SessionInfo,
    pub tab: GuiTab,
    pub games: Vec<GameConfig>,
    pub selected: usize,
    pub drivers: Vec<DriverProfile>,
    pub containers: Vec<tdeck_core::ContainerInfo>,
    pub selected_container: usize,
    pub dxvk_profiles: Vec<DxvkProfile>,
    pub runners: Vec<(String, RunnerKind, Option<PathBuf>)>,
    pub hub_sources: Vec<HubSource>,
    pub hub_input: String,
    /// Index into the hub kind combo (`driver`, `runner`, `dxvk`).
    pub hub_kind: usize,
    pub modal: Option<FormState>,
    pub task_busy: bool,
    pub log: Vec<String>,
    pub status: String,
    pub errors: Vec<String>,
    pub launching: bool,
    launch_rx: Option<Receiver<LaunchEvent>>,
    task_rx: Option<Receiver<TaskEvent>>,
}

impl GuiState {
    pub fn new(paths: DeckPaths) -> Result<Self> {
        auto_bootstrap(&paths)?;
        let session = detect();
        let (games, errors) = load_games_report(&paths.games_dir());
        let drivers = scan_drivers(&paths.drivers_dir());
        let containers = scan_containers(&paths, &games);
        let dxvk_profiles = scan_dxvk(&paths.dxvk_dir());
        let runners = scan_runners(&paths);
        let hub_sources = load_hub(&paths).sources;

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
            tab: GuiTab::Library,
            games,
            selected: 0,
            drivers,
            containers,
            selected_container: 0,
            dxvk_profiles,
            runners,
            hub_sources,
            hub_input: String::new(),
            hub_kind: 0,
            modal: None,
            task_busy: false,
            log,
            status: "ready".to_string(),
            errors: errors
                .iter()
                .map(|(path, err)| format!("{}: {err}", path.display()))
                .collect(),
            launching: false,
            launch_rx: None,
            task_rx: None,
        })
    }

    /// Reload every list that the window displays.
    pub fn refresh(&mut self) {
        let (games, errors) = load_games_report(&self.paths.games_dir());
        self.games = games;
        self.errors = errors
            .iter()
            .map(|(path, err)| format!("{}: {err}", path.display()))
            .collect();
        self.drivers = scan_drivers(&self.paths.drivers_dir());
        self.containers = scan_containers(&self.paths, &self.games);
        self.dxvk_profiles = scan_dxvk(&self.paths.dxvk_dir());
        self.runners = scan_runners(&self.paths);
        self.hub_sources = load_hub(&self.paths).sources;

        if self.selected >= self.games.len() {
            self.selected = self.games.len().saturating_sub(1);
        }
        if self.selected_container >= self.containers.len() {
            self.selected_container = self.containers.len().saturating_sub(1);
        }
    }

    pub fn selected_game(&self) -> Option<&GameConfig> {
        self.games.get(self.selected)
    }

    pub fn set_tab(&mut self, tab: GuiTab) {
        self.tab = tab;
    }

    pub fn next_tab(&mut self) {
        self.tab = self.tab.next();
    }

    /// Open a prefilled modal form. `EditGame` needs a selected profile.
    pub fn open_modal(&mut self, kind: FormKind) {
        let modal = match kind {
            FormKind::AddGame => FormState::new(
                kind,
                "Add game",
                vec![
                    ("Title".to_string(), String::new()),
                    ("Executable".to_string(), String::new()),
                    ("Container".to_string(), "default".to_string()),
                    ("Driver".to_string(), "system".to_string()),
                    ("Resolution".to_string(), "1280x720".to_string()),
                ],
                vec![
                    "Executable accepts C:/Games/foo.exe or a path inside drive_c."
                        .to_string(),
                    "The profile id is derived from the title.".to_string(),
                ],
            ),
            FormKind::NewContainer => FormState::new(
                kind,
                "New container",
                vec![
                    ("Name".to_string(), String::new()),
                    ("Arch".to_string(), "win64".to_string()),
                ],
                vec!["Arch is win32 or win64.".to_string()],
            ),
            FormKind::Import => FormState::new(
                kind,
                "Import component",
                vec![("Path".to_string(), String::new())],
                vec![
                    "Path to a driver, runner, DXVK release or supported archive."
                        .to_string(),
                    "Leave empty to auto-scan the conventional locations.".to_string(),
                ],
            ),
            FormKind::Hub => FormState::new(
                kind,
                "Remote hub",
                vec![
                    ("Source".to_string(), String::new()),
                    ("Kind".to_string(), "driver".to_string()),
                ],
                vec![
                    "Use a builtin name (Turnip, DXVK, Wine-GE), owner/repo or a URL."
                        .to_string(),
                    "Kind is driver, runner or dxvk.".to_string(),
                ],
            ),
            FormKind::EditGame => {
                let Some(game) = self.selected_game() else {
                    self.status = "select a game first".to_string();
                    return;
                };
                let args = game.args.join(" ");
                let env = game
                    .env
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let resolution = game.resolution.clone();
                FormState::new(
                    kind,
                    format!("Edit {}", game.title),
                    vec![
                        ("Resolution".to_string(), resolution),
                        ("Args".to_string(), args),
                        ("Env".to_string(), env),
                    ],
                    vec![
                        "Args are split on whitespace.".to_string(),
                        "Env uses KEY=VALUE entries separated by ';' or newlines."
                            .to_string(),
                    ],
                )
            }
        };
        self.modal = Some(modal);
    }

    pub fn close_modal(&mut self) {
        self.modal = None;
    }

    /// Apply the open modal. Refresh happens after successful changes.
    pub fn submit_modal(&mut self) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        let values: Vec<String> = modal
            .fields
            .iter()
            .map(|(_, value)| value.trim().to_string())
            .collect();

        if modal.kind == FormKind::Hub {
            let query = modal.value(0);
            let kind_text = modal.value(1);
            if query.is_empty() {
                modal.error = Some("enter a source name, owner/repo or URL".to_string());
                self.modal = Some(modal);
                return;
            }
            match parse_hub_kind(&kind_text) {
                Ok(kind) => {
                    if self.task_busy {
                        modal.error =
                            Some("a background task is already running".to_string());
                        self.modal = Some(modal);
                        return;
                    }
                    self.start_download(query, kind);
                }
                Err(err) => {
                    modal.error = Some(err);
                    self.modal = Some(modal);
                }
            }
            return;
        }

        let outcome = match modal.kind {
            FormKind::AddGame => self.finish_add_game(&values),
            FormKind::NewContainer => self.finish_new_container(&values),
            FormKind::Import => self.finish_import(&values),
            FormKind::EditGame => self.finish_edit_game(&values),
            FormKind::Hub => unreachable!("handled above"),
        };

        match outcome {
            Ok(message) => {
                self.log(message.clone());
                self.status = message;
                self.refresh();
            }
            Err(err) => {
                modal.error = Some(err);
                self.modal = Some(modal);
            }
        }
    }

    fn finish_add_game(&mut self, values: &[String]) -> std::result::Result<String, String> {
        let title = text(values, 0);
        let executable = text(values, 1);
        let container = default_text(values, 2, "default");
        let driver = default_text(values, 3, "system");
        let resolution = default_text(values, 4, "1280x720");

        if title.is_empty() {
            return Err("a game title is required".to_string());
        }
        if executable.is_empty() {
            return Err("an executable is required".to_string());
        }

        let id = unique_id(&self.paths.games_dir(), &safe_id(&title));
        let mut game = GameConfig::sample(&id);
        game.title = title;
        game.executable = executable;
        game.container = container;
        game.driver = driver;
        game.resolution = resolution;
        save_game_profile(&self.paths.games_dir(), &game).map_err(|err| err.to_string())?;
        Ok(format!("created game profile '{id}'"))
    }

    fn finish_new_container(
        &mut self,
        values: &[String],
    ) -> std::result::Result<String, String> {
        let name = text(values, 0);
        if name.is_empty() {
            return Err("a container name is required".to_string());
        }
        let arch = parse_arch(&default_text(values, 1, "win64"))?;
        let info = create_container(&self.paths, &name, arch)
            .map_err(|err| err.to_string())?;
        Ok(format!(
            "created container '{}' ({})",
            info.name,
            info.arch.as_str()
        ))
    }

    fn finish_import(&mut self, values: &[String]) -> std::result::Result<String, String> {
        let raw = text(values, 0);
        if raw.is_empty() {
            let report = auto_discover(&self.paths).map_err(|err| err.to_string())?;
            for item in &report.items {
                self.log(item.message.clone());
            }
            for err in &report.errors {
                self.log(format!("discover: {err}"));
            }
            let imported = report.items.iter().filter(|item| item.imported).count();
            return Ok(format!(
                "discovery: {} root(s), {imported} imported, {} error(s)",
                report.scanned.len(),
                report.errors.len()
            ));
        }

        let path = PathBuf::from(&raw);
        let item = import_path(&self.paths, &path, None).map_err(|err| err.to_string())?;
        self.log(item.message.clone());
        Ok(item.message)
    }

    fn finish_edit_game(&mut self, values: &[String]) -> std::result::Result<String, String> {
        let id = self
            .selected_game()
            .map(|game| game.id.clone())
            .ok_or_else(|| "select a game first".to_string())?;
        let mut game = self
            .games
            .iter()
            .find(|game| game.id == id)
            .cloned()
            .ok_or_else(|| "selected game disappeared".to_string())?;

        let resolution = default_text(values, 0, &game.resolution);
        game.resolution = resolution;
        game.args = text(values, 1)
            .split_whitespace()
            .map(str::to_string)
            .collect();

        let mut env = BTreeMap::new();
        for entry in text(values, 2).split([';', '\n']) {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let Some((key, value)) = entry.split_once('=') else {
                return Err(format!("environment entry must be KEY=VALUE: '{entry}'"));
            };
            let key = key.trim();
            if key.is_empty() {
                return Err(format!("environment entry has an empty key: '{entry}'"));
            }
            env.insert(key.to_string(), value.trim().to_string());
        }
        game.env = env;

        save_game_profile(&self.paths.games_dir(), &game).map_err(|err| err.to_string())?;
        Ok(format!("saved game profile '{id}'"))
    }

    /// Delete the highlighted container; `force` ignores games using it.
    pub fn delete_selected_container(&mut self, force: bool) {
        let Some(container) = self.containers.get(self.selected_container).cloned() else {
            self.status = "no container selected".to_string();
            return;
        };
        if !force && container.game_count > 0 {
            self.status = format!(
                "container '{}' is used by {} game(s)",
                container.name, container.game_count
            );
            return;
        }
        match delete_container(&self.paths, &container.name, force, &self.games) {
            Ok(()) => {
                let message = format!("deleted container '{}'", container.name);
                self.log(message.clone());
                self.status = message;
                self.refresh();
            }
            Err(err) => {
                self.status = format!("could not delete container '{}': {err}", container.name);
                self.log(self.status.clone());
            }
        }
    }

    pub fn delete_selected_game(&mut self) {
        let Some(game) = self.selected_game().cloned() else {
            self.status = "no game selected".to_string();
            return;
        };
        match delete_game(&self.paths.games_dir(), &game.id) {
            Ok(_) => {
                let message = format!("deleted game profile '{}'", game.id);
                self.log(message.clone());
                self.status = message;
                self.refresh();
            }
            Err(err) => {
                self.status = format!("could not delete game '{}': {err}", game.id);
                self.log(self.status.clone());
            }
        }
    }

    /// Persist one profile and reload the lists.
    pub fn save_profile(&mut self, game: GameConfig) {
        match save_game_profile(&self.paths.games_dir(), &game) {
            Ok(_) => {
                let message = format!("saved game profile '{}'", game.id);
                self.log(message.clone());
                self.status = message;
                self.refresh();
            }
            Err(err) => {
                self.status = format!("could not save profile: {err}");
                self.log(self.status.clone());
            }
        }
    }

    /// Import a component directory / archive, or auto-scan when `path` is None.
    pub fn start_discovery(&mut self, path: Option<String>) {
        if self.task_busy {
            self.status = "a background task is already running".to_string();
            return;
        }
        let paths = self.paths.clone();
        let (tx, rx) = mpsc::channel();
        self.task_busy = true;
        self.task_rx = Some(rx);
        self.log("── discovery ──");
        self.status = "scanning for components…".to_string();

        std::thread::spawn(move || {
            let log_tx = tx.clone();
            let log = move |line: &str| {
                let _ = log_tx.send(TaskEvent::Log(line.to_string()));
            };

            let result: std::result::Result<String, String> = match path {
                Some(raw) => {
                    let path = PathBuf::from(raw);
                    log(&format!("importing {}", path.display()));
                    match import_path(&paths, &path, None) {
                        Ok(item) => {
                            log(&item.message);
                            Ok(item.message)
                        }
                        Err(err) => Err(err.to_string()),
                    }
                }
                None => match auto_discover(&paths) {
                    Ok(report) => {
                        for root in &report.scanned {
                            log(&format!("scanned {}", root.display()));
                        }
                        for item in &report.items {
                            log(&item.message);
                        }
                        for err in &report.errors {
                            log(&format!("error: {err}"));
                        }
                        let imported =
                            report.items.iter().filter(|item| item.imported).count();
                        Ok(format!(
                            "discovery: {} root(s), {imported} imported, {} error(s)",
                            report.scanned.len(),
                            report.errors.len()
                        ))
                    }
                    Err(err) => Err(err.to_string()),
                },
            };
            let _ = tx.send(TaskEvent::Done(result));
        });
    }

    /// Download a hub entry by builtin name, `owner/repo` or direct URL.
    pub fn start_download(&mut self, query: String, kind: HubKind) {
        if self.task_busy {
            self.status = "a background task is already running".to_string();
            return;
        }
        let query = query.trim().to_string();
        if query.is_empty() {
            self.status = "enter a hub source first".to_string();
            return;
        }

        let paths = self.paths.clone();
        let sources = self.hub_sources.clone();
        let (tx, rx) = mpsc::channel();
        self.task_busy = true;
        self.task_rx = Some(rx);
        self.log(format!("── hub: {query} ──"));
        self.status = format!("resolving {query}…");

        std::thread::spawn(move || {
            let log_tx = tx.clone();
            let mut log = move |line: &str| {
                let _ = log_tx.send(TaskEvent::Log(line.to_string()));
            };
            let client = HubClient::new(&paths);

            let result = (|| -> std::result::Result<String, String> {
                let source = sources
                    .iter()
                    .find(|source| source.name.eq_ignore_ascii_case(&query))
                    .cloned()
                    .or_else(|| {
                        builtin_sources()
                            .into_iter()
                            .find(|source| source.name.eq_ignore_ascii_case(&query))
                    });
                let installed = if let Some(source) = source {
                    client
                        .download_source(&source, &mut log)
                        .map_err(|err| err.to_string())?
                } else if query.starts_with("http://") || query.starts_with("https://") {
                    client
                        .download_url(&query, None, Some(kind), &mut log)
                        .map_err(|err| err.to_string())?
                } else if query.contains('/') {
                    let name = query
                        .rsplit('/')
                        .next()
                        .filter(|name| !name.is_empty())
                        .unwrap_or("download")
                        .to_string();
                    let source = HubSource {
                        name,
                        kind,
                        repo: Some(query.clone()),
                        url: None,
                        asset: None,
                        description: None,
                    };
                    client
                        .download_source(&source, &mut log)
                        .map_err(|err| err.to_string())?
                } else {
                    return Err(format!(
                        "unknown hub source '{query}'; use a name, owner/repo or URL"
                    ));
                };
                Ok(format!(
                    "installed {} '{}'",
                    hub_kind_label(installed.kind),
                    installed.name
                ))
            })();
            let _ = tx.send(TaskEvent::Done(result));
        });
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
        self.poll_tasks();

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

    /// Drain background task messages and reload lists when one finishes.
    pub fn poll_tasks(&mut self) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = self.task_rx.as_ref() {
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

        let mut done = false;
        for event in events {
            match event {
                TaskEvent::Log(line) => self.log.push(line),
                TaskEvent::Done(result) => {
                    done = true;
                    self.task_busy = false;
                    match result {
                        Ok(message) => {
                            self.log(message.clone());
                            self.status = message;
                        }
                        Err(err) => {
                            self.status = "task failed — see log".to_string();
                            self.log.push(format!("task failed: {err}"));
                        }
                    }
                }
            }
        }

        if done || disconnected {
            self.task_rx = None;
            if disconnected && !done {
                self.task_busy = false;
                self.log("background worker stopped unexpectedly");
            }
        }
        if done {
            self.refresh();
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

fn text(values: &[String], index: usize) -> String {
    values.get(index).cloned().unwrap_or_default()
}

fn default_text(values: &[String], index: usize, fallback: &str) -> String {
    let value = text(values, index);
    if value.is_empty() {
        fallback.to_string()
    } else {
        value
    }
}

fn parse_arch(raw: &str) -> std::result::Result<WineArch, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "win64" => Ok(WineArch::Win64),
        "win32" => Ok(WineArch::Win32),
        other => Err(format!("unknown architecture '{other}'; use win32 or win64")),
    }
}

fn parse_hub_kind(raw: &str) -> std::result::Result<HubKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "driver" => Ok(HubKind::Driver),
        "runner" | "wine" => Ok(HubKind::Runner),
        "dxvk" | "vkd3d" => Ok(HubKind::Dxvk),
        other => Err(format!("unknown hub kind '{other}'; use driver, runner or dxvk")),
    }
}

/// Lowercase, filesystem-safe id derived from a title.
fn safe_id(title: &str) -> String {
    let mut id = String::new();
    for ch in title.chars() {
        if id.len() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            id.push(ch.to_ascii_lowercase());
        } else if matches!(ch, '-' | '_') {
            id.push(ch);
        } else {
            id.push('-');
        }
    }
    let id = id.trim_matches('-').to_string();
    if id.is_empty() {
        "game".to_string()
    } else {
        id
    }
}

fn unique_id(games_dir: &Path, base: &str) -> String {
    if !game_path(games_dir, base).exists() {
        return base.to_string();
    }
    for suffix in 2..1000 {
        let candidate = format!("{base}-{suffix}");
        if !game_path(games_dir, &candidate).exists() {
            return candidate;
        }
    }
    base.to_string()
}

pub fn hub_kind_label(kind: HubKind) -> &'static str {
    match kind {
        HubKind::Driver => "driver",
        HubKind::Runner => "runner",
        HubKind::Dxvk => "dxvk",
    }
}

pub fn runner_kind_label(kind: RunnerKind) -> &'static str {
    match kind {
        RunnerKind::Wine => "wine",
        RunnerKind::Proton => "proton",
        RunnerKind::Box64 => "box64",
        RunnerKind::Fex => "fex",
        RunnerKind::Custom => "custom",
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

    #[test]
    fn bootstrap_creates_default_container_and_system_driver() {
        let (_tmp, state) = state_with_games(&[]);
        assert!(state.containers.iter().any(|c| c.name == "default"));
        assert!(state.drivers.iter().any(|d| d.name == "system"));
    }

    #[test]
    fn tabs_cycle_in_order() {
        let (_tmp, mut state) = state_with_games(&[]);
        assert_eq!(state.tab, GuiTab::Library);
        state.next_tab();
        assert_eq!(state.tab, GuiTab::Containers);
        state.next_tab();
        assert_eq!(state.tab, GuiTab::Drivers);
        state.next_tab();
        assert_eq!(state.tab, GuiTab::Hub);
        state.next_tab();
        assert_eq!(state.tab, GuiTab::Library);
        state.set_tab(GuiTab::Containers);
        assert_eq!(state.tab, GuiTab::Containers);
    }

    #[test]
    fn create_and_delete_a_container() {
        let (_tmp, mut state) = state_with_games(&[]);
        state.open_modal(FormKind::NewContainer);
        {
            let modal = state.modal.as_mut().unwrap();
            modal.fields[0].1 = "games32".to_string();
            modal.fields[1].1 = "win32".to_string();
        }
        state.submit_modal();
        assert!(state.modal.is_none());
        let created = state
            .containers
            .iter()
            .find(|c| c.name == "games32")
            .expect("container created");
        assert_eq!(created.arch, WineArch::Win32);
        assert!(state.paths.containers_dir().join("games32").is_dir());

        state.selected_container = state
            .containers
            .iter()
            .position(|c| c.name == "games32")
            .unwrap();
        state.delete_selected_container(false);
        assert!(!state.containers.iter().any(|c| c.name == "games32"));
        assert!(!state.paths.containers_dir().join("games32").exists());
    }

    #[test]
    fn add_game_modal_creates_a_toml_and_delete_removes_it() {
        let (_tmp, mut state) = state_with_games(&[]);
        state.open_modal(FormKind::AddGame);
        {
            let modal = state.modal.as_mut().unwrap();
            modal.fields[0].1 = "Demo Game".to_string();
            modal.fields[1].1 = "C:/Games/demo.exe".to_string();
        }
        state.submit_modal();
        assert!(state.modal.is_none());

        let game = state
            .games
            .iter()
            .find(|game| game.title == "Demo Game")
            .expect("profile loaded");
        assert_eq!(game.id, "demo-game");
        let path = state.paths.games_dir().join("demo-game.toml");
        assert!(path.is_file());

        state.selected = state
            .games
            .iter()
            .position(|game| game.id == "demo-game")
            .unwrap();
        state.delete_selected_game();
        assert!(!path.exists());
        assert!(!state.games.iter().any(|game| game.id == "demo-game"));
    }

    #[test]
    fn add_game_modal_avoids_id_collisions() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        state.open_modal(FormKind::AddGame);
        {
            let modal = state.modal.as_mut().unwrap();
            modal.fields[0].1 = "demo".to_string();
            modal.fields[1].1 = "C:/Games/other.exe".to_string();
        }
        state.submit_modal();
        assert!(state.paths.games_dir().join("demo-2.toml").is_file());
    }

    #[test]
    fn edit_game_modal_updates_resolution_args_and_env() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        state.open_modal(FormKind::EditGame);
        {
            let modal = state.modal.as_mut().unwrap();
            modal.fields[0].1 = "1920x1080".to_string();
            modal.fields[1].1 = "-skipIntro --fullscreen".to_string();
            modal.fields[2].1 = "BOX64_DYNAREC_BIGBLOCK=1; MESA_VK_WSI_PRESENT_MODE=mailbox"
                .to_string();
        }
        state.submit_modal();
        let (games, _) = load_games_report(&state.paths.games_dir());
        let game = games.iter().find(|game| game.id == "demo").unwrap();
        assert_eq!(game.resolution, "1920x1080");
        assert_eq!(game.args, vec!["-skipIntro", "--fullscreen"]);
        assert_eq!(game.env.get("BOX64_DYNAREC_BIGBLOCK").unwrap(), "1");
        assert_eq!(
            game.env.get("MESA_VK_WSI_PRESENT_MODE").unwrap(),
            "mailbox"
        );
    }

    #[test]
    fn discovery_worker_imports_a_driver_directory() {
        let (_tmp, mut state) = state_with_games(&[]);
        let source = tempfile::tempdir().unwrap();
        let driver = source.path().join("turnip-test");
        std::fs::create_dir_all(driver.join("lib")).unwrap();
        std::fs::write(driver.join("lib/libvulkan_freedreno.so"), b"ELF").unwrap();

        state.start_discovery(Some(driver.display().to_string()));
        assert!(state.task_busy);
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.task_busy && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            state.poll_launch();
        }
        assert!(!state.task_busy, "discovery worker did not finish");
        assert!(state
            .drivers
            .iter()
            .any(|driver| driver.name == "turnip-test"));
        assert!(state
            .paths
            .drivers_dir()
            .join("turnip-test/lib/libvulkan_freedreno.so")
            .is_file());
    }

    #[test]
    fn hub_submit_rejects_unknown_kind_without_network() {
        let (_tmp, mut state) = state_with_games(&[]);
        state.open_modal(FormKind::Hub);
        {
            let modal = state.modal.as_mut().unwrap();
            modal.fields[0].1 = "Turnip".to_string();
            modal.fields[1].1 = "bogus".to_string();
        }
        state.submit_modal();
        assert!(state.modal.is_some());
        assert!(state
            .modal
            .as_ref()
            .unwrap()
            .error
            .as_deref()
            .unwrap()
            .contains("unknown hub kind"));
        assert!(!state.task_busy);
    }
}
