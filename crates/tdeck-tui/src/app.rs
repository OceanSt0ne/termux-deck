//! Mutable state of the terminal launcher.

use std::path::Path;
use std::process::ExitStatus;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent};
use tdeck_core::config::{load_games_report, save_game, save_game_profile};
use tdeck_core::container_runner::{
    container_status as query_container_status, kill_container, launch_container_desktop,
    launch_container_tool, ContainerStatus, ContainerTool,
};
use tdeck_core::containers::{
    create_container_with, scan_containers, set_container_driver, set_container_dxvk,
    set_container_runner,
};
use tdeck_core::discover::{auto_discover, import_path};
use tdeck_core::drivers::scan_drivers;
use tdeck_core::dxvk::scan_dxvk;
use tdeck_core::hub::{
    available_sources, builtin_sources, DownloadProgress, HubClient, HubKind, HubSource,
    ReleaseVersion,
};
use tdeck_core::launch::launch_game;
use tdeck_core::runners::scan_runner_info;
use tdeck_core::session::{detect, SessionInfo};
use tdeck_core::{DeckPaths, DriverProfile, DxvkProfile, GameConfig, Result, RunnerKind, WineArch};

/// How long a completed (`Done`) progress bar stays visible before it clears.
const PROGRESS_DONE_LINGER: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Library,
    Containers,
    Hub,
    Logs,
}

impl Tab {
    pub fn title(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::Containers => "Containers",
            Self::Hub => "Remote Hub",
            Self::Logs => "Logs",
        }
    }

    /// One-based tab number shown in the tab bar and bound to `1`-`4`.
    pub fn number(self) -> usize {
        match self {
            Self::Library => 1,
            Self::Containers => 2,
            Self::Hub => 3,
            Self::Logs => 4,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Library => Self::Containers,
            Self::Containers => Self::Hub,
            Self::Hub => Self::Logs,
            Self::Logs => Self::Library,
        }
    }

    fn previous(self) -> Self {
        match self {
            Self::Library => Self::Logs,
            Self::Containers => Self::Library,
            Self::Hub => Self::Containers,
            Self::Logs => Self::Hub,
        }
    }
}

/// Messages from the launch worker thread.
#[derive(Debug)]
pub enum LaunchEvent {
    Log(String),
    Finished(std::result::Result<ExitStatus, String>),
}

/// Which wizard an open [`Form`] belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    AddGame,
    NewContainer,
    Import,
    Hub,
    EditGame,
}

/// One editable line in a modal form.
#[derive(Debug, Clone)]
pub struct FormField {
    pub label: String,
    pub value: String,
    pub hint: String,
    /// Fixed dropdown choices; empty for ordinary text fields.
    pub choices: Vec<String>,
}

/// An open modal wizard.
#[derive(Debug, Clone)]
pub struct Form {
    pub kind: FormKind,
    pub title: String,
    pub fields: Vec<FormField>,
    pub active: usize,
    pub hint: String,
    pub error: Option<String>,
}

impl Form {
    fn value(&self, index: usize) -> String {
        self.fields
            .get(index)
            .map(|field| field.value.trim().to_string())
            .unwrap_or_default()
    }
}

/// Messages from a background maintenance task.
#[derive(Debug)]
enum TaskEvent {
    Log(String),
    Progress(DownloadProgress),
    Done(std::result::Result<String, String>),
}

/// Where a Remote Hub submission should be resolved from.
enum HubChoice {
    Source(HubSource),
    Url(String),
}

/// Messages from the background release-list worker.
#[derive(Debug)]
enum VersionEvent {
    Log(String),
    Loaded(std::result::Result<Vec<ReleaseVersion>, String>),
}

/// One open release picker for a hub source.
#[derive(Debug, Clone)]
pub struct VersionPicker {
    pub source: HubSource,
    pub versions: Vec<ReleaseVersion>,
    pub selected: usize,
    pub loading: bool,
    pub error: Option<String>,
}

/// Test seam for release listing, injected instead of hitting GitHub.
#[cfg(test)]
type ReleaseHook = std::sync::Arc<
    dyn Fn(&HubSource, usize) -> std::result::Result<Vec<ReleaseVersion>, String> + Send + Sync,
>;

/// Test seam for installs, injected instead of downloading a release.
#[cfg(test)]
type InstallHook = std::sync::Arc<
    dyn Fn(&HubSource, Option<&str>, &mut dyn FnMut(&str)) -> std::result::Result<String, String>
        + Send
        + Sync,
>;

pub struct App {
    pub paths: DeckPaths,
    pub session: SessionInfo,
    pub games: Vec<GameConfig>,
    pub selected: usize,
    pub drivers: Vec<DriverProfile>,
    /// Installed Wine runners, refreshed with the other components.
    pub runners: Vec<tdeck_core::runners::RunnerInfo>,
    pub containers: Vec<tdeck_core::ContainerInfo>,
    pub selected_container: usize,
    pub container_statuses: Vec<ContainerStatus>,
    pub dxvk: Vec<DxvkProfile>,
    pub hub_sources: Vec<HubSource>,
    pub selected_hub: usize,
    pub version_picker: Option<VersionPicker>,
    pub tab: Tab,
    pub should_quit: bool,
    pub log: Vec<String>,
    pub errors: Vec<String>,
    pub status: String,
    pub launching: bool,
    launch_rx: Option<Receiver<LaunchEvent>>,
    pub modal: Option<Form>,
    pub task_busy: bool,
    pub task_label: Option<String>,
    task_rx: Option<Receiver<TaskEvent>>,
    version_rx: Option<Receiver<VersionEvent>>,
    /// Live Remote Hub download/extract/build progress, when a task reports it.
    pub download_progress: Option<DownloadProgress>,
    /// When a `Done` progress event was received, so the bar can linger briefly.
    progress_done_at: Option<Instant>,
    /// Start of the current progress task, used to animate unknown totals.
    pub(crate) progress_started_at: Instant,
    #[cfg(test)]
    pub release_hook: Option<ReleaseHook>,
    #[cfg(test)]
    pub install_hook: Option<InstallHook>,
}

impl App {
    pub fn new(paths: DeckPaths) -> Result<Self> {
        let bootstrap = tdeck_core::auto_bootstrap(&paths)?;
        let session = detect();
        let (games, errors) = load_games_report(&paths.games_dir());
        let drivers = scan_drivers(&paths.drivers_dir());
        let runners = scan_runner_info(&paths);
        let containers = scan_containers(&paths, &games);
        let container_statuses = cached_statuses(&paths, &containers);
        let dxvk = scan_dxvk(&paths.dxvk_dir());
        let hub_sources = available_sources(&paths);

        let mut log = vec![format!(
            "TermuxDeck {} — session: {}",
            tdeck_core::VERSION,
            session.mode
        )];
        if bootstrap.created_container {
            log.push("created the default container".to_string());
        }
        for (path, err) in &errors {
            log.push(format!("profile error in {}: {err}", path.display()));
        }
        if games.is_empty() {
            log.push(format!(
                "no games in {}; press 'a' to add one",
                paths.games_dir().display()
            ));
        }

        let mut app = Self {
            paths,
            session,
            games,
            selected: 0,
            drivers,
            runners,
            containers,
            selected_container: 0,
            container_statuses,
            dxvk,
            hub_sources,
            selected_hub: 0,
            version_picker: None,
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
            modal: None,
            task_busy: false,
            task_label: None,
            task_rx: None,
            version_rx: None,
            download_progress: None,
            progress_done_at: None,
            progress_started_at: Instant::now(),
            #[cfg(test)]
            release_hook: None,
            #[cfg(test)]
            install_hook: None,
        };
        app.clamp_selection();
        Ok(app)
    }

    pub fn selected_game(&self) -> Option<&GameConfig> {
        self.games.get(self.selected)
    }

    pub fn selected_container(&self) -> Option<&tdeck_core::ContainerInfo> {
        self.containers.get(self.selected_container)
    }

    pub fn selected_hub_source(&self) -> Option<&HubSource> {
        self.hub_sources.get(self.selected_hub)
    }

    pub fn select_next(&mut self) {
        if !self.games.is_empty() {
            self.selected = (self.selected + 1).min(self.games.len() - 1);
        }
    }

    pub fn select_previous(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// Move the container highlight down, clamped to the last entry.
    pub fn select_container_next(&mut self) {
        if !self.containers.is_empty() {
            self.selected_container = (self.selected_container + 1).min(self.containers.len() - 1);
        }
    }

    /// Move the container highlight up, clamped at zero.
    pub fn select_container_previous(&mut self) {
        self.selected_container = self.selected_container.saturating_sub(1);
    }

    /// Move the hub highlight down, clamped to the last entry.
    pub fn select_hub_next(&mut self) {
        if !self.hub_sources.is_empty() {
            self.selected_hub = (self.selected_hub + 1).min(self.hub_sources.len() - 1);
        }
    }

    /// Move the hub highlight up, clamped at zero.
    pub fn select_hub_previous(&mut self) {
        self.selected_hub = self.selected_hub.saturating_sub(1);
    }

    /// Move the highlight for the active tab. Logs has no list.
    pub fn select_active_next(&mut self) {
        match self.tab {
            Tab::Library => self.select_next(),
            Tab::Containers => self.select_container_next(),
            Tab::Hub => self.select_hub_next(),
            Tab::Logs => {}
        }
    }

    /// Move the highlight for the active tab. Logs has no list.
    pub fn select_active_previous(&mut self) {
        match self.tab {
            Tab::Library => self.select_previous(),
            Tab::Containers => self.select_container_previous(),
            Tab::Hub => self.select_hub_previous(),
            Tab::Logs => {}
        }
    }

    pub fn select_tab(&mut self, tab: Tab) {
        self.tab = tab;
        if tab == Tab::Containers {
            self.refresh_container_statuses();
        }
    }

    pub fn next_tab(&mut self) {
        self.tab = self.tab.next();
        if self.tab == Tab::Containers {
            self.refresh_container_statuses();
        }
    }

    pub fn previous_tab(&mut self) {
        self.tab = self.tab.previous();
        if self.tab == Tab::Containers {
            self.refresh_container_statuses();
        }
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
        self.poll_tasks();
        self.poll_version_fetch();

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

    /// Enter for the active tab: launch a game, open a container desktop, or
    /// open the release picker for the highlighted hub source.
    pub fn enter_active_tab(&mut self) {
        match self.tab {
            Tab::Library => self.request_launch(),
            Tab::Containers => self.launch_selected_container_desktop(),
            Tab::Hub => self.open_version_picker(),
            Tab::Logs => {}
        }
    }

    /// Refresh the cached running state of every container.
    pub fn refresh_container_statuses(&mut self) {
        self.container_statuses = cached_statuses(&self.paths, &self.containers);
    }

    /// Cached status for a container index; a missing entry is "not running".
    pub fn container_status(&self, index: usize) -> ContainerStatus {
        self.container_statuses
            .get(index)
            .copied()
            .unwrap_or_default()
    }

    /// Open the selected container's virtual Wine desktop on a worker thread.
    pub fn launch_selected_container_desktop(&mut self) {
        self.launch_selected_container(None);
    }

    /// Run one Wine built-in program in the selected container.
    pub fn launch_selected_container_tool(&mut self, tool: ContainerTool) {
        self.launch_selected_container(Some(tool));
    }

    fn launch_selected_container(&mut self, tool: Option<ContainerTool>) {
        if self.task_busy {
            self.status = "a background task is already running".to_string();
            return;
        }
        let Some(name) = self
            .selected_container()
            .map(|container| container.name.clone())
        else {
            self.status = "no container selected".to_string();
            return;
        };
        let target = tool.map(ContainerTool::label).unwrap_or("Desktop");
        let paths = self.paths.clone();
        let session = self.session.clone();
        let label = format!("container {name}: {target}");

        self.tab = Tab::Logs;
        self.push_log(format!("── container {name}: {target} ──"));
        self.spawn_task(label, move |log| {
            log(&format!("starting {target} for container '{name}'"));
            let result = match tool {
                Some(tool) => launch_container_tool(&paths, &name, tool, &session, log),
                None => launch_container_desktop(&paths, &name, &session, log),
            };
            result
                .map(|status| format!("container '{name}' exited with {status}"))
                .map_err(|err| err.to_string())
        });
    }

    /// Stop the selected container's Wine processes.
    pub fn kill_selected_container(&mut self) {
        let Some(name) = self
            .selected_container()
            .map(|container| container.name.clone())
        else {
            self.status = "no container selected".to_string();
            return;
        };
        match kill_container(&self.paths, &name) {
            Ok(()) => {
                let message = format!("container '{name}' stopped");
                self.status = message.clone();
                self.push_log(message);
            }
            Err(err) => {
                let message = format!("could not stop container '{name}': {err}");
                self.status = "kill failed — see Logs".to_string();
                self.push_log(message);
            }
        }
        self.refresh_components();
    }

    /// Fetch the selected source's releases and open the picker on a worker
    /// thread; the TUI keeps drawing while the lookup runs.
    pub fn open_version_picker(&mut self) {
        if self.version_rx.is_some() {
            self.status = "releases are already loading".to_string();
            return;
        }
        let Some(source) = self.selected_hub_source().cloned() else {
            self.status = "no hub source selected".to_string();
            return;
        };
        let paths = self.paths.clone();
        let name = source.name.clone();
        let (tx, rx) = mpsc::channel();

        self.version_picker = Some(VersionPicker {
            source: source.clone(),
            versions: Vec::new(),
            selected: 0,
            loading: true,
            error: None,
        });
        self.version_rx = Some(rx);
        self.status = format!("fetching releases for {name}");
        self.push_log(format!("── hub: fetching releases for '{name}' ──"));

        #[cfg(test)]
        let release_hook = self.release_hook.clone();

        std::thread::spawn(move || {
            let log_tx = tx.clone();
            let log = move |line: &str| {
                let _ = log_tx.send(VersionEvent::Log(line.to_string()));
            };
            log("querying GitHub releases");
            let result = {
                #[cfg(test)]
                {
                    if let Some(hook) = release_hook {
                        hook(&source, 15)
                    } else {
                        let client = HubClient::new(&paths);
                        client
                            .fetch_source_releases(&source, 15)
                            .map_err(|err| err.to_string())
                    }
                }
                #[cfg(not(test))]
                {
                    let client = HubClient::new(&paths);
                    client
                        .fetch_source_releases(&source, 15)
                        .map_err(|err| err.to_string())
                }
            };
            let _ = tx.send(VersionEvent::Loaded(result));
        });
    }

    pub fn version_picker_open(&self) -> bool {
        self.version_picker.is_some()
    }

    /// Select the next release in the open picker.
    pub fn select_version_next(&mut self) {
        if let Some(picker) = self.version_picker.as_mut() {
            if !picker.versions.is_empty() {
                picker.selected = (picker.selected + 1).min(picker.versions.len() - 1);
            }
        }
    }

    /// Select the previous release in the open picker.
    pub fn select_version_previous(&mut self) {
        if let Some(picker) = self.version_picker.as_mut() {
            picker.selected = picker.selected.saturating_sub(1);
        }
    }

    /// Route one key press while the release picker is open.
    pub fn handle_version_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.version_picker = None;
                self.status = "release picker closed".to_string();
            }
            KeyCode::Up | KeyCode::Char('k') => self.select_version_previous(),
            KeyCode::Down | KeyCode::Char('j') => self.select_version_next(),
            KeyCode::Enter => self.install_selected_version(),
            KeyCode::Char('i') => {
                self.version_picker = None;
                self.install_selected_hub_source();
            }
            _ => {}
        }
    }

    /// Install the highlighted release tag, pinned exactly.
    pub fn install_selected_version(&mut self) {
        if self.task_busy {
            self.status = "a background task is already running".to_string();
            return;
        }
        let Some(picker) = self.version_picker.take() else {
            return;
        };
        if picker.loading {
            self.version_picker = Some(picker);
            self.status = "releases are still loading".to_string();
            return;
        }
        let Some(version) = picker.versions.get(picker.selected) else {
            self.status = picker
                .error
                .clone()
                .unwrap_or_else(|| "no release selected".to_string());
            self.version_picker = Some(picker);
            return;
        };
        let tag = version.tag.clone();
        let source = picker.source.clone();
        self.install_hub_release(source, Some(tag));
    }

    /// Download the highlighted hub source's latest release on a worker thread.
    pub fn install_selected_hub_source(&mut self) {
        let Some(source) = self.selected_hub_source().cloned() else {
            self.status = "no hub source selected".to_string();
            return;
        };
        self.install_hub_release(source, None);
    }

    /// Download one hub release (latest when `version` is `None`) and install
    /// it under the core-provided versioned name.
    fn install_hub_release(&mut self, source: HubSource, version: Option<String>) {
        if self.task_busy {
            self.status = "a background task is already running".to_string();
            return;
        }
        let paths = self.paths.clone();
        let kind = hub_kind_label(source.kind);
        let name = source.name.clone();
        let version_label = version.as_deref().unwrap_or("latest");
        let label = format!("hub {kind}: {name} {version_label}");

        self.tab = Tab::Logs;
        self.push_log(format!(
            "── hub: installing {kind} '{name}' ({version_label}) ──"
        ));

        #[cfg(test)]
        let install_hook = self.install_hook.clone();

        self.spawn_task_with_progress(label, move |log, progress| {
            #[cfg(test)]
            {
                if let Some(hook) = install_hook {
                    return hook(&source, version.as_deref(), log);
                }
            }
            let client = HubClient::new(&paths);
            let installed = client
                .install_from_hub_with_progress(&source, version.as_deref(), None, log, progress)
                .map_err(|err| err.to_string())?;
            let message = format!(
                "hub: installed {} '{}'",
                hub_kind_label(installed.kind),
                installed.name
            );
            log(&message);
            Ok(message)
        });
    }

    pub fn cycle_driver(&mut self, forward: bool) {
        let Some(game) = self.selected_game() else {
            return;
        };
        if self.drivers.is_empty() {
            self.status = "no drivers imported yet (press 'i' to import)".to_string();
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
            self.status = "no containers yet (press 'n' to create one)".to_string();
            return;
        }
        let current = game.container.clone();
        let names: Vec<String> = self.containers.iter().map(|c| c.name.clone()).collect();
        let next = step(&names, &current, forward);
        self.apply_container(&next);
    }

    /// Driver values shown in the container dropdowns: system plus imports.
    fn container_driver_choices(&self) -> Vec<String> {
        let mut names = vec!["system".to_string()];
        for driver in &self.drivers {
            if !names.iter().any(|name| name == &driver.name) {
                names.push(driver.name.clone());
            }
        }
        names
    }

    /// Runner values shown in the container dropdowns: system plus installed
    /// Wine runners. Box64/FEX are CPU translators, not launchable runners.
    fn container_runner_choices(&self) -> Vec<String> {
        let mut names = vec!["system".to_string()];
        for runner in &self.runners {
            if matches!(runner.kind, RunnerKind::Box64 | RunnerKind::Fex) {
                continue;
            }
            if !names.iter().any(|name| name == &runner.name) {
                names.push(runner.name.clone());
            }
        }
        names
    }

    /// DXVK values shown in the container dropdowns: none plus installed builds.
    fn container_dxvk_choices(&self) -> Vec<String> {
        let mut names = vec!["none".to_string()];
        for profile in &self.dxvk {
            if !names.iter().any(|name| name == &profile.name) {
                names.push(profile.name.clone());
            }
        }
        names
    }

    /// Cycle the selected container's default driver and persist it.
    pub fn cycle_container_driver(&mut self, forward: bool) {
        let Some((name, current)) = self.selected_container().map(|container| {
            (
                container.name.clone(),
                container
                    .default_driver
                    .clone()
                    .unwrap_or_else(|| "system".to_string()),
            )
        }) else {
            self.status = "no container selected".to_string();
            return;
        };
        let choices = self.container_driver_choices();
        let next = step(&choices, &current, forward);
        let value = (next != "system").then_some(next.as_str());
        match set_container_driver(&self.paths, &name, value) {
            Ok(()) => {
                self.refresh_components();
                self.status = format!("container '{name}' driver -> {next}");
            }
            Err(err) => {
                let message = format!("could not set driver for '{name}': {err}");
                self.status = message.clone();
                self.push_log(message);
            }
        }
    }

    /// Cycle the selected container's default runner and persist it.
    pub fn cycle_container_runner(&mut self, forward: bool) {
        let Some((name, current)) = self.selected_container().map(|container| {
            (
                container.name.clone(),
                container
                    .default_runner
                    .clone()
                    .unwrap_or_else(|| "system".to_string()),
            )
        }) else {
            self.status = "no container selected".to_string();
            return;
        };
        let choices = self.container_runner_choices();
        let next = step(&choices, &current, forward);
        let value = (next != "system").then_some(next.as_str());
        match set_container_runner(&self.paths, &name, value) {
            Ok(()) => {
                self.refresh_components();
                self.status = format!("container '{name}' runner -> {next}");
            }
            Err(err) => {
                let message = format!("could not set runner for '{name}': {err}");
                self.status = message.clone();
                self.push_log(message);
            }
        }
    }

    /// Cycle the selected container's default DXVK build and persist it.
    pub fn cycle_container_dxvk(&mut self, forward: bool) {
        let Some((name, current)) = self.selected_container().map(|container| {
            (
                container.name.clone(),
                container
                    .default_dxvk
                    .clone()
                    .unwrap_or_else(|| "none".to_string()),
            )
        }) else {
            self.status = "no container selected".to_string();
            return;
        };
        let choices = self.container_dxvk_choices();
        let next = step(&choices, &current, forward);
        let value = (next != "none").then_some(next.as_str());
        match set_container_dxvk(&self.paths, &name, value) {
            Ok(()) => {
                self.refresh_components();
                self.status = format!("container '{name}' dxvk -> {next}");
            }
            Err(err) => {
                let message = format!("could not set dxvk for '{name}': {err}");
                self.status = message.clone();
                self.push_log(message);
            }
        }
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

    // ── modals ──────────────────────────────────────────────────────────────

    pub fn modal_open(&self) -> bool {
        self.modal.is_some()
    }

    pub fn close_modal(&mut self) {
        self.modal = None;
    }

    /// Build the defaults for one of the wizards.
    pub fn open_modal(&mut self, kind: FormKind) {
        let form = match kind {
            FormKind::AddGame => Form {
                kind,
                title: "Add Game".to_string(),
                fields: vec![
                    field("Title", "", "display name"),
                    field("Executable", "", "C:/Games/game.exe"),
                    field("Container", "default", "Wine prefix"),
                    field("Driver", "system", "system or imported driver"),
                    field("Resolution", "1280x720", "WIDTHxHEIGHT"),
                ],
                active: 0,
                hint: "Tab next · Enter save · Esc cancel".to_string(),
                error: None,
            },
            FormKind::NewContainer => Form {
                kind,
                title: "New Container".to_string(),
                fields: vec![
                    field("Name", "", "letters, digits, '-' or '_'"),
                    field("Arch", "win64", "win32 or win64"),
                    choice_field(
                        "Driver",
                        "system",
                        self.container_driver_choices(),
                        "system or imported driver",
                    ),
                    choice_field(
                        "Runner",
                        "system",
                        self.container_runner_choices(),
                        "system or installed runner",
                    ),
                ],
                active: 0,
                hint: "Tab next · ←/→ choose · Enter create · Esc cancel".to_string(),
                error: None,
            },
            FormKind::Import => Form {
                kind,
                title: "Import Components".to_string(),
                fields: vec![field("Path", "", "empty = scan /sdcard, ~, $PREFIX")],
                active: 0,
                hint: "Tab next · Enter import · Esc cancel".to_string(),
                error: None,
            },
            FormKind::Hub => Form {
                kind,
                title: "Remote Hub".to_string(),
                fields: vec![
                    field("Source", "", "name, owner/repo or URL"),
                    field("Kind", "driver", "driver|runner|dxvk"),
                ],
                active: 0,
                hint: "Tab next · Enter download · Esc cancel".to_string(),
                error: None,
            },
            FormKind::EditGame => {
                let Some(game) = self.selected_game() else {
                    self.status = "nothing to edit".to_string();
                    return;
                };
                let title = format!("Edit Game — {}", game.title);
                let resolution = game.resolution.clone();
                let args = game.args.join(" ");
                let env = game
                    .env
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join(";");
                Form {
                    kind,
                    title,
                    fields: vec![
                        field("Resolution", &resolution, "WIDTHxHEIGHT"),
                        field("Args", &args, "space separated"),
                        field("Env", &env, "KEY=VALUE;KEY=VALUE"),
                    ],
                    active: 0,
                    hint: "Tab next · Enter save · Esc cancel".to_string(),
                    error: None,
                }
            }
        };
        self.modal = Some(form);
    }

    /// Route one key press while a modal is open.
    pub fn handle_modal_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.close_modal();
                return;
            }
            KeyCode::Enter => {
                self.submit_modal();
                return;
            }
            _ => {}
        }

        let Some(form) = self.modal.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Tab | KeyCode::Down => {
                if !form.fields.is_empty() {
                    form.active = (form.active + 1) % form.fields.len();
                    form.error = None;
                }
            }
            KeyCode::BackTab | KeyCode::Up => {
                if !form.fields.is_empty() {
                    form.active = (form.active + form.fields.len() - 1) % form.fields.len();
                    form.error = None;
                }
            }
            KeyCode::Left | KeyCode::Right => {
                let forward = key.code == KeyCode::Right;
                if let Some(active) = form.fields.get_mut(form.active) {
                    if !active.choices.is_empty() {
                        let count = active.choices.len();
                        let index = active
                            .choices
                            .iter()
                            .position(|choice| choice == &active.value);
                        let next = match index {
                            Some(index) if forward => (index + 1) % count,
                            Some(index) => (index + count - 1) % count,
                            None => 0,
                        };
                        active.value = active.choices[next].clone();
                        form.error = None;
                    }
                }
            }
            KeyCode::Backspace => {
                if let Some(active) = form.fields.get_mut(form.active) {
                    if active.choices.is_empty() {
                        active.value.pop();
                        form.error = None;
                    }
                }
            }
            KeyCode::Char(c) => {
                if let Some(active) = form.fields.get_mut(form.active) {
                    if active.choices.is_empty() {
                        active.value.push(c);
                        form.error = None;
                    }
                }
            }
            _ => {}
        }
    }

    /// Validate and apply the open modal.
    pub fn submit_modal(&mut self) {
        let Some(form) = self.modal.take() else {
            return;
        };
        match form.kind {
            FormKind::AddGame => self.submit_add_game(form),
            FormKind::NewContainer => self.submit_new_container(form),
            FormKind::Import => self.submit_import(form),
            FormKind::Hub => self.submit_hub(form),
            FormKind::EditGame => self.submit_edit_game(form),
        }
    }

    fn submit_add_game(&mut self, form: Form) {
        let title = form.value(0);
        let executable = form.value(1);
        let container = value_or(&form.value(2), "default");
        let driver = value_or(&form.value(3), "system");
        let resolution = value_or(&form.value(4), "1280x720");

        if title.is_empty() {
            return self.fail_form(form, "title is required");
        }
        if executable.is_empty() {
            return self.fail_form(form, "executable is required");
        }

        let id = unique_game_id(&self.paths.games_dir(), &title);
        let mut game = GameConfig::sample(&id);
        game.title = title.clone();
        game.executable = executable;
        game.container = container;
        game.driver = driver;
        game.resolution = resolution;

        let path = match save_game_profile(&self.paths.games_dir(), &game) {
            Ok(path) => path,
            Err(err) => return self.fail_form(form, err.to_string()),
        };
        self.reload_games();
        self.status = format!("added {title}");
        self.push_log(format!("saved profile {}", path.display()));
    }

    fn submit_new_container(&mut self, form: Form) {
        let name = form.value(0);
        let arch_text = form.value(1);
        let driver = optional_choice(&form.value(2));
        let runner = optional_choice(&form.value(3));
        if name.is_empty() {
            return self.fail_form(form, "container name is required");
        }
        let arch = match arch_text.to_ascii_lowercase().as_str() {
            "" | "win64" => WineArch::Win64,
            "win32" => WineArch::Win32,
            other => {
                return self.fail_form(form, format!("arch must be win32 or win64, got '{other}'"))
            }
        };
        match create_container_with(&self.paths, &name, arch, driver, runner) {
            Ok(_) => {
                self.refresh_components();
                self.status = format!("container {name} ready");
                self.push_log(format!("container {name} ready ({})", arch.as_str()));
            }
            Err(err) => return self.fail_form(form, err.to_string()),
        }
    }

    fn submit_import(&mut self, form: Form) {
        let path_text = form.value(0);
        let paths = self.paths.clone();
        self.spawn_task("import".to_string(), move |log| {
            if path_text.is_empty() {
                let report = auto_discover(&paths).map_err(|e| e.to_string())?;
                for item in &report.items {
                    log(&item.message);
                }
                for error in &report.errors {
                    log(&format!("import error: {error}"));
                }
                let imported = report.items.iter().filter(|item| item.imported).count();
                let skipped = report.items.len() - imported;
                Ok(format!(
                    "import: {imported} imported, {skipped} already present, {} errors",
                    report.errors.len()
                ))
            } else {
                let item =
                    import_path(&paths, Path::new(&path_text), None).map_err(|e| e.to_string())?;
                log(&item.message);
                Ok(format!("import: {}", item.message))
            }
        });
    }

    fn submit_hub(&mut self, form: Form) {
        let source = form.value(0);
        let kind_text = form.value(1);
        if source.is_empty() {
            return self.fail_form(form, "source is required");
        }
        let kind = match parse_hub_kind(&kind_text) {
            Some(kind) => kind,
            None => {
                return self.fail_form(
                    form,
                    format!("kind must be driver, runner or dxvk, got '{kind_text}'"),
                )
            }
        };
        let choice = match hub_choice(&source, kind, &self.hub_sources) {
            Ok(choice) => choice,
            Err(err) => return self.fail_form(form, err),
        };
        let paths = self.paths.clone();
        let label = format!("hub {}", hub_kind_name(kind));
        self.spawn_task_with_progress(label, move |log, progress| {
            let client = HubClient::new(&paths);
            let installed = match choice {
                HubChoice::Source(source) => {
                    client.install_from_hub_with_progress(&source, None, None, log, progress)
                }
                HubChoice::Url(url) => {
                    client.download_url_with_progress(&url, None, Some(kind), log, progress)
                }
            }
            .map_err(|e| e.to_string())?;
            let message = format!(
                "hub: installed {} '{}'",
                hub_kind_name(installed.kind),
                installed.name
            );
            log(&message);
            Ok(message)
        });
    }

    fn submit_edit_game(&mut self, form: Form) {
        let Some(current) = self.selected_game().cloned() else {
            return self.fail_form(form, "no game selected");
        };
        let resolution = form.value(0);
        let args = form.value(1);
        let env = form.value(2);

        let mut game = current;
        if !resolution.is_empty() {
            game.resolution = resolution;
        }
        game.args = args.split_whitespace().map(str::to_string).collect();
        game.env.clear();
        for part in env.split(';') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let Some((key, value)) = part.split_once('=') else {
                return self
                    .fail_form(form, format!("environment must be KEY=VALUE, got '{part}'"));
            };
            game.env
                .insert(key.trim().to_string(), value.trim().to_string());
        }

        let title = game.title.clone();
        let path = match save_game_profile(&self.paths.games_dir(), &game) {
            Ok(path) => path,
            Err(err) => return self.fail_form(form, err.to_string()),
        };
        self.reload_games();
        self.status = format!("updated {title}");
        self.push_log(format!("saved profile {}", path.display()));
    }

    fn fail_form(&mut self, mut form: Form, message: impl Into<String>) {
        form.error = Some(message.into());
        self.modal = Some(form);
    }

    // ── background maintenance ──────────────────────────────────────────────

    fn spawn_task<F>(&mut self, label: String, work: F)
    where
        F: FnOnce(&mut dyn FnMut(&str)) -> std::result::Result<String, String> + Send + 'static,
    {
        if self.task_busy {
            self.status = "a background task is already running".to_string();
            return;
        }
        let (tx, rx) = mpsc::channel();
        let log_tx = tx.clone();
        self.close_modal();
        self.task_busy = true;
        self.task_label = Some(label.clone());
        self.task_rx = Some(rx);
        self.status = format!("{label} started");
        self.push_log(format!("task started: {label}"));
        self.start_progress();

        std::thread::spawn(move || {
            let mut log = move |line: &str| {
                let _ = log_tx.send(TaskEvent::Log(line.to_string()));
            };
            let result = work(&mut log);
            let _ = tx.send(TaskEvent::Done(result));
        });
    }

    /// Spawn a task that can stream both log lines and live progress updates.
    fn spawn_task_with_progress<F>(&mut self, label: String, work: F)
    where
        F: FnOnce(
                &mut dyn FnMut(&str),
                &mut dyn FnMut(DownloadProgress),
            ) -> std::result::Result<String, String>
            + Send
            + 'static,
    {
        if self.task_busy {
            self.status = "a background task is already running".to_string();
            return;
        }
        let (tx, rx) = mpsc::channel();
        let log_tx = tx.clone();
        let progress_tx = tx.clone();
        self.close_modal();
        self.task_busy = true;
        self.task_label = Some(label.clone());
        self.task_rx = Some(rx);
        self.status = format!("{label} started");
        self.push_log(format!("task started: {label}"));
        self.start_progress();

        std::thread::spawn(move || {
            let mut log = move |line: &str| {
                let _ = log_tx.send(TaskEvent::Log(line.to_string()));
            };
            let mut progress = move |update: DownloadProgress| {
                let _ = progress_tx.send(TaskEvent::Progress(update));
            };
            let result = work(&mut log, &mut progress);
            let _ = tx.send(TaskEvent::Done(result));
        });
    }

    /// Clear any previous bar and restart the animation clock for a new task.
    fn start_progress(&mut self) {
        self.clear_progress();
        self.progress_started_at = Instant::now();
    }

    fn clear_progress(&mut self) {
        self.download_progress = None;
        self.progress_done_at = None;
    }

    /// Store one progress update and timestamp a completed stage.
    fn apply_progress(&mut self, progress: DownloadProgress) {
        self.progress_done_at = if progress.stage == "Done" {
            Some(Instant::now())
        } else {
            None
        };
        self.download_progress = Some(progress);
    }

    /// Drop a `Done` bar once it has lingered for [`PROGRESS_DONE_LINGER`].
    fn expire_progress(&mut self) {
        if let Some(done_at) = self.progress_done_at {
            if done_at.elapsed() >= PROGRESS_DONE_LINGER {
                self.clear_progress();
            }
        }
    }

    /// Drain background maintenance messages.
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

        let mut finished = false;
        for event in events {
            match event {
                TaskEvent::Log(line) => self.push_log(line),
                TaskEvent::Progress(progress) => self.apply_progress(progress),
                TaskEvent::Done(result) => {
                    finished = true;
                    self.task_busy = false;
                    self.task_label = None;
                    match result {
                        Ok(message) => {
                            self.push_log(message.clone());
                            self.status = message;
                            // Keep a `Done` bar for its linger window; drop any
                            // other bar so a stale one cannot remain.
                            if self
                                .download_progress
                                .as_ref()
                                .is_some_and(|progress| progress.stage != "Done")
                            {
                                self.clear_progress();
                            }
                        }
                        Err(err) => {
                            self.clear_progress();
                            self.status = "task failed — see Logs".to_string();
                            self.push_log(format!("task failed: {err}"));
                        }
                    }
                    self.refresh_components();
                }
            }
        }

        if finished || disconnected {
            self.task_rx = None;
            if disconnected && !finished {
                self.task_busy = false;
                self.task_label = None;
                self.clear_progress();
                self.push_log("task worker stopped unexpectedly".to_string());
            }
        }

        self.expire_progress();
    }

    /// Drain the background release-list worker.
    fn poll_version_fetch(&mut self) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = self.version_rx.as_ref() {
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

        let mut loaded = false;
        for event in events {
            match event {
                VersionEvent::Log(line) => self.push_log(line),
                VersionEvent::Loaded(result) => {
                    loaded = true;
                    self.version_rx = None;
                    self.apply_version_result(result);
                }
            }
        }

        if disconnected && !loaded {
            self.version_rx = None;
            if let Some(picker) = self.version_picker.as_mut() {
                picker.loading = false;
                picker.error = Some("release worker stopped unexpectedly".to_string());
            }
            self.status = "release lookup failed — see Logs".to_string();
            self.push_log("release worker stopped unexpectedly".to_string());
        }
    }

    fn apply_version_result(&mut self, result: std::result::Result<Vec<ReleaseVersion>, String>) {
        match result {
            Ok(versions) => {
                let count = versions.len();
                let mut message = None;
                if let Some(picker) = self.version_picker.as_mut() {
                    picker.versions = versions;
                    picker.selected = 0;
                    picker.loading = false;
                    picker.error = None;
                    let name = picker.source.name.clone();
                    message = Some(if count == 0 {
                        format!("no releases for {name}")
                    } else {
                        format!("{count} releases for {name}")
                    });
                }
                match message {
                    Some(message) => {
                        self.status = message.clone();
                        self.push_log(format!("hub: {message}"));
                    }
                    None => self.push_log(format!(
                        "hub: fetched {count} releases after the picker closed"
                    )),
                }
            }
            Err(err) => {
                let open = self.version_picker.is_some();
                if let Some(picker) = self.version_picker.as_mut() {
                    picker.loading = false;
                    picker.error = Some(err.clone());
                }
                if open {
                    self.status = "release lookup failed — see Logs".to_string();
                }
                self.push_log(format!("release lookup failed: {err}"));
            }
        }
    }

    fn refresh_components(&mut self) {
        self.drivers = scan_drivers(&self.paths.drivers_dir());
        self.runners = scan_runner_info(&self.paths);
        self.containers = scan_containers(&self.paths, &self.games);
        self.dxvk = scan_dxvk(&self.paths.dxvk_dir());
        self.hub_sources = available_sources(&self.paths);
        self.refresh_container_statuses();
        self.clamp_selection();
    }

    fn reload_games(&mut self) {
        let (games, errors) = load_games_report(&self.paths.games_dir());
        self.games = games;
        self.errors = errors
            .iter()
            .map(|(path, err)| format!("{}: {err}", path.display()))
            .collect();
        self.runners = scan_runner_info(&self.paths);
        self.containers = scan_containers(&self.paths, &self.games);
        self.dxvk = scan_dxvk(&self.paths.dxvk_dir());
        self.refresh_container_statuses();
        self.clamp_selection();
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
        if self.containers.is_empty() {
            self.selected_container = 0;
        } else {
            self.selected_container = self.selected_container.min(self.containers.len() - 1);
        }
        if self.hub_sources.is_empty() {
            self.selected_hub = 0;
        } else {
            self.selected_hub = self.selected_hub.min(self.hub_sources.len() - 1);
        }
        if self.container_statuses.len() != self.containers.len() {
            self.refresh_container_statuses();
        }
    }
}

/// Best-effort cached running state for every container.
fn cached_statuses(
    paths: &DeckPaths,
    containers: &[tdeck_core::ContainerInfo],
) -> Vec<ContainerStatus> {
    containers
        .iter()
        .map(|container| query_container_status(paths, &container.name).unwrap_or_default())
        .collect()
}

fn field(label: &str, value: &str, hint: &str) -> FormField {
    FormField {
        label: label.to_string(),
        value: value.to_string(),
        hint: hint.to_string(),
        choices: Vec::new(),
    }
}

fn choice_field(label: &str, value: &str, choices: Vec<String>, hint: &str) -> FormField {
    FormField {
        label: label.to_string(),
        value: value.to_string(),
        hint: hint.to_string(),
        choices,
    }
}

fn value_or(value: &str, fallback: &str) -> String {
    if value.is_empty() {
        fallback.to_string()
    } else {
        value.to_string()
    }
}

/// Turn an empty or `system` dropdown value into an unset core option.
fn optional_choice(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("system") {
        None
    } else {
        Some(value.to_string())
    }
}

fn safe_game_id(title: &str) -> String {
    let mut id = String::new();
    for ch in title.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            id.push(ch);
        } else {
            id.push('-');
        }
    }
    let id = id.trim_matches('-').to_string();
    let id: String = id.chars().take(48).collect();
    if id.is_empty() {
        "game".to_string()
    } else {
        id
    }
}

fn unique_game_id(games_dir: &Path, title: &str) -> String {
    let base = safe_game_id(title);
    let mut candidate = base.clone();
    let mut suffix = 2;
    while games_dir.join(format!("{candidate}.toml")).exists() {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    candidate
}

fn parse_hub_kind(value: &str) -> Option<HubKind> {
    match value.to_ascii_lowercase().as_str() {
        "driver" => Some(HubKind::Driver),
        "runner" => Some(HubKind::Runner),
        "dxvk" => Some(HubKind::Dxvk),
        _ => None,
    }
}

fn hub_kind_name(kind: HubKind) -> &'static str {
    match kind {
        HubKind::Driver => "driver",
        HubKind::Runner => "runner",
        HubKind::Dxvk => "dxvk",
    }
}

pub(crate) fn hub_kind_label(kind: HubKind) -> &'static str {
    match kind {
        HubKind::Driver => "Driver",
        HubKind::Runner => "Runner",
        HubKind::Dxvk => "DXVK",
    }
}

/// Resolve a hub modal entry against the visible catalogue, then the builtins.
fn hub_choice(
    source: &str,
    kind: HubKind,
    available: &[HubSource],
) -> std::result::Result<HubChoice, String> {
    if let Some(found) = available
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(source))
        .cloned()
    {
        return Ok(HubChoice::Source(found));
    }
    if let Some(builtin) = builtin_sources()
        .into_iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(source))
    {
        return Ok(HubChoice::Source(builtin));
    }
    let lower = source.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Ok(HubChoice::Url(source.to_string()));
    }
    if source.contains('/') {
        let name = source
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or("component")
            .to_string();
        return Ok(HubChoice::Source(HubSource {
            name,
            kind,
            repo: Some(source.to_string()),
            url: None,
            asset: None,
            description: None,
        }));
    }
    Err("source must be a built-in name, owner/repo, or URL".to_string())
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
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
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

    fn write_elf(path: &Path, machine: u16) {
        let mut header = [0u8; 20];
        header[..4].copy_from_slice(b"\x7fELF");
        header[18..20].copy_from_slice(&machine.to_le_bytes());
        std::fs::write(path, header).unwrap();
    }

    fn add_runner(app: &App, name: &str) {
        let dir = app.paths.runners_dir().join(name);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        write_elf(&dir.join("bin/wine"), 0xB7);
    }

    fn add_dxvk(app: &App, name: &str) {
        let dir = app.paths.dxvk_dir().join(name).join("x64");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("d3d11.dll"), b"DLL").unwrap();
    }

    fn set_field(app: &mut App, label: &str, value: &str) {
        let form = app.modal.as_mut().expect("modal is open");
        let field = form
            .fields
            .iter_mut()
            .find(|field| field.label == label)
            .unwrap_or_else(|| panic!("no field named {label}"));
        field.value = value.to_string();
    }

    fn release(tag: &str, published_at: Option<&str>) -> ReleaseVersion {
        ReleaseVersion {
            tag: tag.to_string(),
            published_at: published_at.map(str::to_string),
            assets: Vec::new(),
        }
    }

    fn open_picker_with(app: &mut App, tags: &[&str]) {
        let source = app.selected_hub_source().cloned().expect("hub source");
        app.version_picker = Some(VersionPicker {
            source,
            versions: tags
                .iter()
                .enumerate()
                .map(|(index, tag)| {
                    let published = if index == 0 {
                        Some("2026-02-03T00:00:00Z")
                    } else {
                        None
                    };
                    release(tag, published)
                })
                .collect(),
            selected: 0,
            loading: false,
            error: None,
        });
    }

    fn wait_for_idle(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while (app.task_busy || app.version_picker.as_ref().is_some_and(|p| p.loading))
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
            app.poll_launch();
        }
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
        assert_eq!(app.tab, Tab::Containers);
        app.next_tab();
        assert_eq!(app.tab, Tab::Hub);
        app.next_tab();
        assert_eq!(app.tab, Tab::Logs);
        app.next_tab();
        assert_eq!(app.tab, Tab::Library);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Logs);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Hub);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Containers);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Library);
    }

    #[test]
    fn selecting_each_tab_sets_the_active_tab() {
        let (_tmp, mut app) = app_with_games(&["a"]);
        app.select_tab(Tab::Containers);
        assert_eq!(app.tab, Tab::Containers);
        assert_eq!(app.tab.number(), 2);
        app.select_tab(Tab::Hub);
        assert_eq!(app.tab, Tab::Hub);
        app.select_tab(Tab::Logs);
        assert_eq!(app.tab, Tab::Logs);
        app.select_tab(Tab::Library);
        assert_eq!(app.tab, Tab::Library);
    }

    #[test]
    fn container_selection_clamps_at_both_ends() {
        let (_tmp, mut app) = app_with_games(&[]);
        create_container(&app.paths, "two", WineArch::Win64).unwrap();
        create_container(&app.paths, "three", WineArch::Win64).unwrap();
        app.refresh_components();
        assert_eq!(app.containers.len(), 3);
        assert_eq!(app.selected_container, 0);

        app.select_container_previous();
        assert_eq!(app.selected_container, 0);
        for _ in 0..10 {
            app.select_container_next();
        }
        assert_eq!(app.selected_container, app.containers.len() - 1);
        assert_eq!(
            app.selected_container().map(|c| c.name.as_str()),
            Some("two")
        );

        app.containers.pop();
        app.clamp_selection();
        assert_eq!(app.selected_container, app.containers.len() - 1);
    }

    #[test]
    fn hub_sources_are_available_and_include_requested_entries() {
        let (_tmp, app) = app_with_games(&[]);
        assert!(!app.hub_sources.is_empty());
        for name in ["purple-turnip", "proton-wine", "dxvk-sarek", "box64"] {
            assert!(
                app.hub_sources
                    .iter()
                    .any(|source| source.name.eq_ignore_ascii_case(name)),
                "missing hub source {name}"
            );
        }
    }

    #[test]
    fn hub_selection_clamps_at_both_ends() {
        let (_tmp, mut app) = app_with_games(&[]);
        assert!(!app.hub_sources.is_empty());
        assert_eq!(app.selected_hub, 0);
        app.select_hub_previous();
        assert_eq!(app.selected_hub, 0);
        for _ in 0..(app.hub_sources.len() + 5) {
            app.select_hub_next();
        }
        assert_eq!(app.selected_hub, app.hub_sources.len() - 1);
    }

    #[test]
    fn opening_version_picker_fetches_releases_in_background() {
        let (_tmp, mut app) = app_with_games(&[]);
        let expected = vec![
            release("v2.0.0", Some("2026-02-03T00:00:00Z")),
            release("v1.0.0", None),
        ];
        let hook_versions = expected.clone();
        app.release_hook = Some(std::sync::Arc::new(
            move |_source: &HubSource, limit: usize| {
                assert_eq!(limit, 15);
                Ok(hook_versions.clone())
            },
        ));

        let selected_name = app.selected_hub_source().unwrap().name.clone();
        app.select_tab(Tab::Hub);
        app.open_version_picker();

        assert!(app.version_picker_open());
        let picker = app.version_picker.as_ref().unwrap();
        assert!(picker.loading);
        assert_eq!(picker.source.name, selected_name);

        wait_for_idle(&mut app);

        let picker = app.version_picker.as_ref().unwrap();
        assert!(!picker.loading);
        assert!(picker.error.is_none());
        assert_eq!(picker.versions, expected);
        assert_eq!(picker.selected, 0);
        assert!(app.log.iter().any(|line| line.contains("2 releases for")));
    }

    #[test]
    fn version_picker_selection_clamps_at_both_ends() {
        let (_tmp, mut app) = app_with_games(&[]);
        open_picker_with(&mut app, &["v1", "v2", "v3"]);

        assert_eq!(app.version_picker.as_ref().unwrap().selected, 0);
        app.select_version_previous();
        assert_eq!(app.version_picker.as_ref().unwrap().selected, 0);
        for _ in 0..10 {
            app.select_version_next();
        }
        assert_eq!(app.version_picker.as_ref().unwrap().selected, 2);

        app.handle_version_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.version_picker.as_ref().unwrap().selected, 1);
        app.handle_version_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.version_picker.as_ref().unwrap().selected, 2);
    }

    #[test]
    fn installing_selected_version_requests_the_exact_tag() {
        let (_tmp, mut app) = app_with_games(&[]);
        open_picker_with(&mut app, &["v1.0.0", "v2.1.3"]);
        let source_name = app.version_picker.as_ref().unwrap().source.name.clone();
        app.version_picker.as_mut().unwrap().selected = 1;

        let recorded: std::sync::Arc<std::sync::Mutex<Option<(String, Option<String>)>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let recorder = recorded.clone();
        app.install_hook = Some(std::sync::Arc::new(
            move |source: &HubSource, version: Option<&str>, log: &mut dyn FnMut(&str)| {
                log("hook install");
                *recorder.lock().unwrap() =
                    Some((source.name.clone(), version.map(str::to_string)));
                Ok("installed".to_string())
            },
        ));

        app.handle_version_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(!app.version_picker_open());
        assert!(app.task_busy);
        wait_for_idle(&mut app);
        assert!(!app.task_busy);
        assert_eq!(app.tab, Tab::Logs);

        let request = recorded.lock().unwrap().clone();
        assert_eq!(request, Some((source_name, Some("v2.1.3".to_string()))));
        assert!(app.log.iter().any(|line| line.contains("hook install")));
    }

    #[test]
    fn latest_install_request_has_no_version() {
        let (_tmp, mut app) = app_with_games(&[]);
        let source_name = app.selected_hub_source().unwrap().name.clone();
        let recorded: std::sync::Arc<std::sync::Mutex<Option<(String, Option<String>)>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let recorder = recorded.clone();
        app.install_hook = Some(std::sync::Arc::new(
            move |source: &HubSource, version: Option<&str>, _log: &mut dyn FnMut(&str)| {
                *recorder.lock().unwrap() =
                    Some((source.name.clone(), version.map(str::to_string)));
                Ok("latest installed".to_string())
            },
        ));

        app.install_selected_hub_source();
        wait_for_idle(&mut app);

        assert_eq!(recorded.lock().unwrap().clone(), Some((source_name, None)));
    }

    #[test]
    fn escape_closes_version_picker_without_quitting() {
        let (_tmp, mut app) = app_with_games(&[]);
        open_picker_with(&mut app, &["v1"]);
        assert!(app.version_picker_open());

        app.handle_version_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        assert!(!app.version_picker_open());
        assert!(!app.should_quit);
        assert!(app.status.contains("closed"));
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
        let names: Vec<&str> = app.drivers.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["system", "swrast", "turnip"]);

        app.games[0].driver = "system".into();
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
        assert!(app
            .containers
            .iter()
            .any(|c| c.name == "two" && c.game_count == 1));
    }

    #[test]
    fn cycling_without_components_is_a_status_message() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        assert_eq!(app.drivers.len(), 1);
        assert_eq!(app.drivers[0].name, "system");
        assert_eq!(app.containers.len(), 1);
        assert_eq!(app.containers[0].name, "default");

        app.games[0].driver = "system".into();
        app.cycle_driver(true);
        assert_eq!(app.games[0].driver, "system");

        app.games[0].container = "default".into();
        app.cycle_container(true);
        assert_eq!(app.games[0].container, "default");
    }

    #[test]
    fn cycling_container_defaults_persists_driver_runner_and_dxvk() {
        let (_tmp, mut app) = app_with_games(&[]);
        add_driver(&app, "turnip");
        add_runner(&app, "wine-builds-11.23");
        add_dxvk(&app, "sarek");
        app.refresh_components();
        assert_eq!(app.selected_container().unwrap().name, "default");
        assert!(app
            .runners
            .iter()
            .any(|runner| runner.name == "wine-builds-11.23"));

        app.cycle_container_driver(true);
        assert_eq!(
            app.selected_container().unwrap().default_driver.as_deref(),
            Some("turnip")
        );
        assert!(app.status.contains("driver -> turnip"));

        app.cycle_container_runner(true);
        assert_eq!(
            app.selected_container().unwrap().default_runner.as_deref(),
            Some("wine-builds-11.23")
        );
        assert!(app.status.contains("runner -> wine-builds-11.23"));

        app.cycle_container_dxvk(true);
        assert_eq!(
            app.selected_container().unwrap().default_dxvk.as_deref(),
            Some("sarek")
        );
        assert!(app.status.contains("dxvk -> sarek"));

        app.cycle_container_driver(false);
        app.cycle_container_runner(false);
        app.cycle_container_dxvk(false);
        let container = app.selected_container().unwrap();
        assert_eq!(container.default_driver, None);
        assert_eq!(container.default_runner, None);
        assert_eq!(container.default_dxvk, None);
    }

    #[test]
    fn box64_and_fex_runners_are_not_container_runner_choices() {
        let (_tmp, mut app) = app_with_games(&[]);
        add_runner(&app, "wine-builds-11.23");
        add_runner(&app, "box64-v0.3.6");
        add_runner(&app, "fex-emu");
        app.refresh_components();

        let names = app.container_runner_choices();
        assert!(names.iter().any(|name| name == "system"));
        assert!(names.iter().any(|name| name == "wine-builds-11.23"));
        assert!(!names.iter().any(|name| name == "box64-v0.3.6"));
        assert!(!names.iter().any(|name| name == "fex-emu"));
    }

    #[test]
    fn new_container_modal_has_driver_and_runner_choices() {
        let (_tmp, mut app) = app_with_games(&[]);
        add_driver(&app, "turnip");
        add_runner(&app, "wine-builds-11.23");
        app.refresh_components();

        app.open_modal(FormKind::NewContainer);
        let form = app.modal.as_ref().expect("modal is open");
        assert_eq!(form.fields.len(), 4);
        let labels: Vec<&str> = form
            .fields
            .iter()
            .map(|field| field.label.as_str())
            .collect();
        assert_eq!(labels, vec!["Name", "Arch", "Driver", "Runner"]);
        assert_eq!(form.fields[2].value, "system");
        assert_eq!(form.fields[3].value, "system");
        assert!(form.fields[2].choices.iter().any(|name| name == "system"));
        assert!(form.fields[2].choices.iter().any(|name| name == "turnip"));
        assert!(form.fields[3]
            .choices
            .iter()
            .any(|name| name == "wine-builds-11.23"));
    }

    #[test]
    fn arrows_cycle_dropdown_fields_without_typing() {
        let (_tmp, mut app) = app_with_games(&[]);
        add_driver(&app, "turnip");
        app.refresh_components();
        app.open_modal(FormKind::NewContainer);
        app.modal.as_mut().unwrap().active = 2;

        app.handle_modal_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.modal.as_ref().unwrap().fields[2].value, "turnip");
        app.handle_modal_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.modal.as_ref().unwrap().fields[2].value, "system");
        app.handle_modal_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(app.modal.as_ref().unwrap().fields[2].value, "turnip");

        app.handle_modal_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        assert_eq!(app.modal.as_ref().unwrap().fields[2].value, "turnip");
    }

    #[test]
    fn new_container_modal_stores_the_selected_driver_and_runner() {
        let (_tmp, mut app) = app_with_games(&[]);
        app.open_modal(FormKind::NewContainer);
        set_field(&mut app, "Name", "custom");
        set_field(&mut app, "Driver", "turnip");
        set_field(&mut app, "Runner", "wine-builds-11.23");
        app.submit_modal();

        let container = app
            .containers
            .iter()
            .find(|container| container.name == "custom")
            .expect("custom container was created");
        assert_eq!(container.default_driver.as_deref(), Some("turnip"));
        assert_eq!(
            container.default_runner.as_deref(),
            Some("wine-builds-11.23")
        );
    }

    #[test]
    fn log_is_bounded() {
        let (_tmp, mut app) = app_with_games(&[]);
        for i in 0..2200 {
            app.log(format!("line {i}"));
        }
        assert!(app.log.len() <= 2000);
    }

    #[test]
    fn add_game_modal_creates_a_toml() {
        let (_tmp, mut app) = app_with_games(&[]);
        app.open_modal(FormKind::AddGame);
        assert!(app.modal_open());
        set_field(&mut app, "Title", "My Game");
        set_field(&mut app, "Executable", "C:/Games/my.exe");
        app.submit_modal();

        assert!(!app.modal_open());
        let path = app.paths.games_dir().join("my-game.toml");
        assert!(path.is_file());
        let (games, errors) = load_games_report(&app.paths.games_dir());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].id, "my-game");
        assert_eq!(games[0].title, "My Game");
        assert_eq!(games[0].driver, "system");
        assert_eq!(games[0].container, "default");
        assert_eq!(app.games.len(), 1);
    }

    #[test]
    fn new_container_modal_creates_drive_c() {
        let (_tmp, mut app) = app_with_games(&[]);
        app.open_modal(FormKind::NewContainer);
        set_field(&mut app, "Name", "drive_c");
        app.submit_modal();

        let container = app.paths.containers_dir().join("drive_c");
        assert!(container.join("drive_c/windows/system32").is_dir());
        assert!(app.containers.iter().any(|c| c.name == "drive_c"));
    }

    #[test]
    fn edit_game_modal_updates_resolution_args_and_env() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        app.open_modal(FormKind::EditGame);
        set_field(&mut app, "Resolution", "1920x1080");
        set_field(&mut app, "Args", "-fullscreen -skipIntro");
        set_field(
            &mut app,
            "Env",
            "BOX64_DYNAREC_BIGBLOCK=1; MESA_VK_WSI_PRESENT_MODE=mailbox; ",
        );
        app.submit_modal();

        let game = &app.games[0];
        assert_eq!(game.resolution, "1920x1080");
        assert_eq!(game.args, vec!["-fullscreen", "-skipIntro"]);
        assert_eq!(
            game.env.get("BOX64_DYNAREC_BIGBLOCK").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            game.env.get("MESA_VK_WSI_PRESENT_MODE").map(String::as_str),
            Some("mailbox")
        );

        let (games, _) = load_games_report(&app.paths.games_dir());
        assert_eq!(games[0], *game);
    }

    #[test]
    fn import_modal_imports_a_driver_directory() {
        let (tmp, mut app) = app_with_games(&[]);
        let incoming = tmp.path().join("incoming");
        std::fs::create_dir_all(incoming.join("lib")).unwrap();
        std::fs::write(incoming.join("lib/libvulkan_freedreno.so"), b"ELF").unwrap();

        app.open_modal(FormKind::Import);
        set_field(&mut app, "Path", incoming.to_str().unwrap());
        app.submit_modal();

        let deadline = Instant::now() + Duration::from_secs(5);
        while app.task_busy && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            app.poll_launch();
        }
        assert!(!app.task_busy, "import task did not finish");
        assert!(app
            .paths
            .drivers_dir()
            .join("incoming/lib/libvulkan_freedreno.so")
            .is_file());
        assert!(app.drivers.iter().any(|d| d.name == "incoming"));
        assert!(app
            .log
            .iter()
            .any(|line| line.contains("imported driver 'incoming'")));
    }

    #[test]
    fn done_progress_is_timestamped_then_expires() {
        let (_tmp, mut app) = app_with_games(&[]);

        app.apply_progress(progress("Downloading", Some(64.0)));
        assert!(app.download_progress.is_some());
        assert!(app.progress_done_at.is_none());

        app.apply_progress(progress("Done", Some(100.0)));
        assert_eq!(app.download_progress.as_ref().unwrap().stage, "Done");
        assert!(app.progress_done_at.is_some());

        // Backdate the timestamp so the linger window has already elapsed.
        app.progress_done_at =
            Some(Instant::now() - PROGRESS_DONE_LINGER - Duration::from_millis(1));
        app.poll_tasks();
        assert!(app.download_progress.is_none());
        assert!(app.progress_done_at.is_none());
    }

    fn progress(stage: &str, percent: Option<f32>) -> DownloadProgress {
        DownloadProgress {
            item_name: "wine-builds-11.23".to_string(),
            stage: stage.to_string(),
            percent,
            downloaded_bytes: 98 * 1024 * 1024,
            total_bytes: Some(153 * 1024 * 1024),
            speed_bps: 4 * 1024 * 1024,
        }
    }

    #[test]
    fn escape_closes_a_modal() {
        let (_tmp, mut app) = app_with_games(&[]);
        app.open_modal(FormKind::AddGame);
        assert!(app.modal_open());
        app.handle_modal_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.modal_open());
    }
}
