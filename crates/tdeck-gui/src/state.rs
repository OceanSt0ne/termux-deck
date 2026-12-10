//! State shared by the imgui window and the launch / task workers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use tdeck_core::bootstrap::auto_bootstrap;
use tdeck_core::config::{delete_game, game_path, load_games_report, save_game, save_game_profile};
use tdeck_core::containers::{
    add_drive_map as core_add_drive_map, clone_container, create_container_with, delete_container,
    load_container, remove_drive_map as core_remove_drive_map, scan_containers, set_services_mode,
    set_windows_version,
};
use tdeck_core::discover::{auto_discover, import_path};
use tdeck_core::drivers::scan_drivers;
use tdeck_core::dxvk::scan_dxvk;
use tdeck_core::hub::{
    available_sources, builtin_sources, DownloadProgress, HubClient, HubKind, HubSource,
    ReleaseVersion,
};
use tdeck_core::launch::launch_game;
use tdeck_core::runners::scan_all_runner_info;
use tdeck_core::session::{detect, SessionInfo};
use tdeck_core::telemetry::{self, TelemetrySnapshot};
use tdeck_core::{
    container_status, kill_all_wine as core_kill_all_wine, kill_container,
    launch_container_desktop_with, launch_container_tool_with, run_ad_hoc_exe_with,
    set_container_defaults, set_container_runner, test_driver_icd, ContainerDefaults,
    ContainerLaunchOptions, ContainerStatus, ContainerTool, DeckPaths, DllOverride, DriverProfile,
    DxvkProfile, GameConfig, PerfPreset, Result, RunnerInfo, TaskLock, Tweaks, WineArch,
    X11Backend,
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

/// Independent cockpit windows the launcher can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKind {
    Library,
    ModMenu,
    EngineRoom,
    Hangar,
    Telemetry,
}

impl WindowKind {
    pub const ALL: [WindowKind; 5] = [
        WindowKind::Library,
        WindowKind::ModMenu,
        WindowKind::EngineRoom,
        WindowKind::Hangar,
        WindowKind::Telemetry,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Library => "Quick Test & Games",
            Self::ModMenu => "Drivers & Hub",
            Self::EngineRoom => "Advanced Overrides",
            Self::Hangar => "Containers",
            Self::Telemetry => "Logs",
        }
    }
}

/// Which cockpit windows are currently visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowVisibility {
    pub library: bool,
    pub modmenu: bool,
    pub engine_room: bool,
    pub hangar: bool,
    pub telemetry: bool,
}

impl Default for WindowVisibility {
    fn default() -> Self {
        Self {
            library: true,
            modmenu: true,
            engine_room: false,
            hangar: true,
            telemetry: false,
        }
    }
}

impl WindowVisibility {
    pub fn get(&self, kind: WindowKind) -> bool {
        match kind {
            WindowKind::Library => self.library,
            WindowKind::ModMenu => self.modmenu,
            WindowKind::EngineRoom => self.engine_room,
            WindowKind::Hangar => self.hangar,
            WindowKind::Telemetry => self.telemetry,
        }
    }

    pub fn set(&mut self, kind: WindowKind, visible: bool) {
        match kind {
            WindowKind::Library => self.library = visible,
            WindowKind::ModMenu => self.modmenu = visible,
            WindowKind::EngineRoom => self.engine_room = visible,
            WindowKind::Hangar => self.hangar = visible,
            WindowKind::Telemetry => self.telemetry = visible,
        }
    }

    pub fn toggle(&mut self, kind: WindowKind) {
        let visible = self.get(kind);
        self.set(kind, !visible);
    }
}

/// Named cockpit arrangements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutPreset {
    DefaultCockpit,
    ContainersFocus,
    FullTuning,
}

impl LayoutPreset {
    pub const ALL: [LayoutPreset; 3] = [
        LayoutPreset::DefaultCockpit,
        LayoutPreset::ContainersFocus,
        LayoutPreset::FullTuning,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::DefaultCockpit => "Default Cockpit",
            Self::ContainersFocus => "Containers Focus",
            Self::FullTuning => "Full Tuning",
        }
    }

    pub fn visibility(self) -> WindowVisibility {
        match self {
            Self::DefaultCockpit => WindowVisibility {
                library: true,
                modmenu: true,
                engine_room: false,
                hangar: true,
                telemetry: false,
            },
            Self::ContainersFocus => WindowVisibility {
                library: false,
                modmenu: true,
                engine_room: false,
                hangar: true,
                telemetry: false,
            },
            Self::FullTuning => WindowVisibility {
                library: true,
                modmenu: true,
                engine_room: true,
                hangar: true,
                telemetry: true,
            },
        }
    }
}

/// Severity filter for the log pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFilter {
    All,
    Info,
    Warn,
    Error,
}

impl LogFilter {
    pub const ALL: [LogFilter; 4] = [
        LogFilter::All,
        LogFilter::Info,
        LogFilter::Warn,
        LogFilter::Error,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Info => "Info",
            Self::Warn => "Warn",
            Self::Error => "Error",
        }
    }

    pub fn matches(self, line: &str) -> bool {
        let level = log_level(line);
        match self {
            Self::All => true,
            Self::Info => level == Self::Info,
            Self::Warn => matches!(level, Self::Warn | Self::Error),
            Self::Error => level == Self::Error,
        }
    }
}

fn log_level(line: &str) -> LogFilter {
    if line.contains("ERR")
        || line.contains("error")
        || line.contains("fail")
        || line.contains("panic")
    {
        LogFilter::Error
    } else if line.contains("WARN") || line.contains("warn") {
        LogFilter::Warn
    } else {
        LogFilter::Info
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
    Releases(Vec<ReleaseVersion>),
    Progress(DownloadProgress),
    DriverTest(tdeck_core::DriverTestReport),
    Done(std::result::Result<String, String>),
}

/// How long a finished download stays visible before the bar disappears.
const DOWNLOAD_PROGRESS_LINGER: Duration = Duration::from_secs(4);

pub struct GuiState {
    pub paths: DeckPaths,
    pub session: SessionInfo,
    pub tab: GuiTab,
    pub games: Vec<GameConfig>,
    pub selected: usize,
    pub drivers: Vec<DriverProfile>,
    pub containers: Vec<tdeck_core::ContainerInfo>,
    pub selected_container: usize,
    pub container_statuses: Vec<ContainerStatus>,
    pub container_search: String,
    pub driver_search: String,
    /// Path entered in Quick Test for an out-of-library executable.
    pub ad_hoc_exe: String,
    /// Last Quick Test status line.
    pub ad_hoc_status: String,
    /// Whether the Quick Test launch adds the DXVK benchmark HUD.
    pub benchmark_hud: bool,
    /// Index into [`GuiState::drivers`] highlighted in Drivers & Hub.
    pub selected_driver: usize,
    /// Last Vulkan ICD probe result.
    pub driver_test: Option<tdeck_core::DriverTestReport>,
    /// Driver name belonging to [`GuiState::driver_test`].
    pub driver_test_driver: String,
    pub task_label: String,
    pub dxvk_profiles: Vec<DxvkProfile>,
    pub runners: Vec<RunnerInfo>,
    pub hub_sources: Vec<HubSource>,
    /// Source selected for release browsing in the Remote Hub modal.
    pub hub_selected_source: Option<String>,
    /// Releases fetched for the selected source, newest first.
    pub hub_versions: Vec<ReleaseVersion>,
    /// Index into [`GuiState::hub_versions`].
    pub hub_version_index: usize,
    /// Last status reported under the Hub action buttons.
    pub hub_status: String,
    /// Last fetch/install error shown under the Hub action buttons.
    pub hub_error: Option<String>,
    pub hub_input: String,
    /// Index into the hub kind combo (`driver`, `runner`, `dxvk`).
    pub hub_kind: usize,
    /// Per-launch overrides edited in LAUNCH DEFAULTS.
    pub launch_options: ContainerLaunchOptions,
    pub modal: Option<FormState>,
    /// Live progress for the Remote Hub download / extraction / Box64 build.
    pub download_progress: Option<DownloadProgress>,
    task_lock: TaskLock,
    /// Container name awaiting a second click on Delete.
    pub delete_confirm: Option<String>,
    /// Game id awaiting a second click on Delete in the library.
    pub pending_game_delete: Option<String>,
    pub task_failed: bool,
    pub log: Vec<String>,
    pub status: String,
    pub errors: Vec<String>,
    pub launching: bool,
    pub windows: WindowVisibility,
    pub layout: LayoutPreset,
    pub search: String,
    pub tweaks: Tweaks,
    pub tweaks_dirty: bool,
    pub telemetry: TelemetrySnapshot,
    pub log_filter: LogFilter,
    pub new_container_arch: usize,
    pub clone_target: String,
    pub windows_version_index: usize,
    pub services_essential: bool,
    pub dll_new_name: String,
    pub dll_new_mode: usize,
    pub env_new_key: String,
    pub env_new_value: String,
    pub drive_letter: String,
    pub drive_path: String,
    pub kill_status: String,
    launch_rx: Option<Receiver<LaunchEvent>>,
    task_rx: Option<Receiver<TaskEvent>>,
    download_progress_done_at: Option<Instant>,
    last_telemetry: Instant,
}

impl GuiState {
    pub fn new(paths: DeckPaths) -> Result<Self> {
        auto_bootstrap(&paths)?;
        let session = detect();
        let (games, errors) = load_games_report(&paths.games_dir());
        let drivers = scan_drivers(&paths.drivers_dir());
        let containers = scan_containers(&paths, &games);
        let dxvk_profiles = scan_dxvk(&paths.dxvk_dir());
        let runners = scan_all_runner_info(&paths);
        let hub_sources = available_sources(&paths);

        let mut log = vec![format!(
            "TermuxDeck {} - {} - {} games",
            tdeck_core::VERSION,
            session.mode,
            games.len()
        )];
        for (path, err) in &errors {
            log.push(format!("profile error in {}: {err}", path.display()));
        }

        let mut state = Self {
            paths,
            session,
            tab: GuiTab::Library,
            games,
            selected: 0,
            drivers,
            containers,
            selected_container: 0,
            container_statuses: Vec::new(),
            container_search: String::new(),
            driver_search: String::new(),
            ad_hoc_exe: String::new(),
            ad_hoc_status: String::new(),
            benchmark_hud: false,
            selected_driver: 0,
            driver_test: None,
            driver_test_driver: String::new(),
            task_label: String::new(),
            dxvk_profiles,
            runners,
            hub_sources,
            hub_selected_source: None,
            hub_versions: Vec::new(),
            hub_version_index: 0,
            hub_status: String::new(),
            hub_error: None,
            hub_input: String::new(),
            hub_kind: 0,
            launch_options: ContainerLaunchOptions::default(),
            modal: None,
            download_progress: None,
            task_lock: TaskLock::new(),
            delete_confirm: None,
            pending_game_delete: None,
            task_failed: false,
            log,
            status: "ready".to_string(),
            errors: errors
                .iter()
                .map(|(path, err)| format!("{}: {err}", path.display()))
                .collect(),
            launching: false,
            windows: WindowVisibility::default(),
            layout: LayoutPreset::DefaultCockpit,
            search: String::new(),
            tweaks: Tweaks::default(),
            tweaks_dirty: false,
            telemetry: TelemetrySnapshot::default(),
            log_filter: LogFilter::All,
            new_container_arch: 0,
            clone_target: String::new(),
            windows_version_index: 0,
            services_essential: false,
            dll_new_name: String::new(),
            dll_new_mode: 0,
            env_new_key: String::new(),
            env_new_value: String::new(),
            drive_letter: String::new(),
            drive_path: String::new(),
            kill_status: String::new(),
            launch_rx: None,
            task_rx: None,
            download_progress_done_at: None,
            last_telemetry: Instant::now(),
        };
        state.load_tweaks_for_selected();
        state.refresh_container_statuses();
        state.refresh_telemetry();
        state.sync_launch_options();
        Ok(state)
    }

    /// Reload every list that the window displays.
    pub fn refresh(&mut self) {
        let selected_id = self.games.get(self.selected).map(|game| game.id.clone());
        let selected_container = self
            .selected_container_info()
            .map(|container| container.name.clone());
        let (games, errors) = load_games_report(&self.paths.games_dir());
        self.games = games;
        self.errors = errors
            .iter()
            .map(|(path, err)| format!("{}: {err}", path.display()))
            .collect();
        self.drivers = scan_drivers(&self.paths.drivers_dir());
        self.containers = scan_containers(&self.paths, &self.games);
        self.dxvk_profiles = scan_dxvk(&self.paths.dxvk_dir());
        self.runners = scan_all_runner_info(&self.paths);
        self.hub_sources = available_sources(&self.paths);
        if let Some(name) = self.hub_selected_source.as_deref() {
            if !self
                .hub_sources
                .iter()
                .any(|source| source.name.eq_ignore_ascii_case(name))
            {
                self.hub_selected_source = None;
                self.hub_versions.clear();
                self.hub_version_index = 0;
            }
        }

        if let Some(id) = selected_id {
            if let Some(index) = self.games.iter().position(|game| game.id == id) {
                self.selected = index;
            } else if self.selected >= self.games.len() {
                self.selected = self.games.len().saturating_sub(1);
            }
        } else if self.selected >= self.games.len() {
            self.selected = self.games.len().saturating_sub(1);
        }
        if self.selected_container >= self.containers.len() {
            self.selected_container = self.containers.len().saturating_sub(1);
        }
        if self.selected_driver >= self.drivers.len() {
            self.selected_driver = self.drivers.len().saturating_sub(1);
        }
        let selection_changed = selected_container.as_deref()
            != self
                .selected_container_info()
                .map(|container| container.name.as_str());
        self.refresh_container_statuses();
        self.load_tweaks_for_selected();
        if selection_changed {
            self.sync_launch_options();
        }
    }

    pub fn selected_game(&self) -> Option<&GameConfig> {
        self.games.get(self.selected)
    }

    /// Whether a background worker currently holds the task lock.
    pub fn task_busy(&self) -> bool {
        self.task_lock.is_busy()
    }

    /// Show or hide one cockpit window.
    pub fn toggle_window(&mut self, kind: WindowKind) {
        self.windows.toggle(kind);
    }

    /// Set the visibility of one cockpit window.
    pub fn set_window(&mut self, kind: WindowKind, visible: bool) {
        self.windows.set(kind, visible);
    }

    /// Apply a named arrangement and its window visibility.
    pub fn apply_layout(&mut self, preset: LayoutPreset) {
        self.layout = preset;
        self.windows = preset.visibility();
    }

    /// Select a game by index and load its tweaks.
    pub fn select_game(&mut self, index: usize) {
        if index < self.games.len() {
            self.selected = index;
            self.load_tweaks_for_selected();
        }
    }

    /// Copy the selected game's tweaks into the editor buffer.
    pub fn load_tweaks_for_selected(&mut self) {
        self.tweaks = self
            .selected_game()
            .map(|game| game.tweaks.clone())
            .unwrap_or_default();
        self.tweaks_dirty = false;
    }

    /// Persist the tweak editor buffer into the selected game profile.
    pub fn save_tweaks(&mut self) {
        let Some(mut game) = self.selected_game().cloned() else {
            self.status = "no game selected".to_string();
            return;
        };
        let id = game.id.clone();
        let snapshot = self.tweaks.clone();
        game.tweaks = snapshot.clone();
        self.save_profile(game);
        let persisted = self
            .games
            .iter()
            .find(|game| game.id == id)
            .map(|game| game.tweaks == snapshot)
            .unwrap_or(false);
        if persisted {
            self.status = format!("tweaks saved to {id}");
            self.tweaks_dirty = false;
        }
    }

    /// Apply a named performance preset and persist it immediately.
    pub fn apply_perf_preset(&mut self, preset: PerfPreset) {
        self.tweaks.apply_preset(preset);
        self.tweaks_dirty = true;
        self.save_tweaks();
        let message = format!("preset {} applied", preset.label());
        self.log(message.clone());
        self.status = message;
    }

    /// Ask every Wine prefix to stop using the resolved runners, never PATH.
    pub fn kill_all_wine(&mut self) {
        let summary = core_kill_all_wine(&self.paths);
        let message = summary.message();
        self.kill_status = message.clone();
        self.status = message.clone();
        self.log(message);
        self.refresh_container_statuses();
    }

    /// Clone the highlighted container's prefix into a new container id.
    pub fn clone_selected_container(&mut self, target: &str) {
        let target = target.trim();
        if target.is_empty() {
            self.status = "enter a target container name".to_string();
            return;
        }
        let Some(source) = self
            .containers
            .get(self.selected_container)
            .map(|container| container.name.clone())
        else {
            self.status = "no container selected".to_string();
            return;
        };
        match clone_container(&self.paths, &source, target) {
            Ok(info) => {
                let message = format!("cloned container '{}' to '{}'", source, info.name);
                self.log(message.clone());
                self.status = message;
            }
            Err(err) => {
                let message = format!("could not clone container '{source}': {err}");
                self.log(message.clone());
                self.status = message;
            }
        }
        self.refresh();
    }

    pub fn set_container_windows_version(&mut self, container: &str, version: &str) {
        match set_windows_version(&self.paths, container, version) {
            Ok(()) => {
                let message = format!("container '{container}' -> {version}");
                self.log(message.clone());
                self.status = message;
            }
            Err(err) => {
                let message = format!("could not set Windows version on '{container}': {err}");
                self.log(message.clone());
                self.status = message;
            }
        }
        self.refresh();
    }

    pub fn set_container_services(&mut self, container: &str, essential: bool) {
        let mode = if essential { "essential" } else { "full" };
        match set_services_mode(&self.paths, container, mode) {
            Ok(()) => {
                let message = format!("container '{container}' services: {mode}");
                self.log(message.clone());
                self.status = message;
            }
            Err(err) => {
                let message = format!("could not set services on '{container}': {err}");
                self.log(message.clone());
                self.status = message;
            }
        }
        self.refresh();
    }

    pub fn add_drive_map(&mut self, container: &str, letter: &str, target: &str) {
        let target = target.trim();
        if target.is_empty() {
            self.status = "enter a drive target path".to_string();
            return;
        }
        match core_add_drive_map(&self.paths, container, letter, Path::new(target)) {
            Ok(()) => {
                let message = format!("mapped drive {letter}: in '{container}'");
                self.log(message.clone());
                self.status = message;
            }
            Err(err) => {
                let message = format!("could not map drive {letter}: in '{container}': {err}");
                self.log(message.clone());
                self.status = message;
            }
        }
        self.refresh();
    }

    pub fn remove_drive_map(&mut self, container: &str, letter: &str) {
        match core_remove_drive_map(&self.paths, container, letter) {
            Ok(()) => {
                let message = format!("removed drive {letter}: from '{container}'");
                self.log(message.clone());
                self.status = message;
            }
            Err(err) => {
                let message = format!("could not remove drive {letter}: from '{container}': {err}");
                self.log(message.clone());
                self.status = message;
            }
        }
        self.refresh();
    }

    /// Add (or replace) one `WINEDLLOVERRIDES` entry and persist it.
    pub fn add_dll_override(&mut self, dll: &str, mode: &str) {
        let dll = dll.trim();
        let mode = mode.trim();
        let entry = DllOverride {
            dll: dll.to_string(),
            mode: mode.to_string(),
        };
        if !entry.is_valid() {
            self.status = format!("invalid DLL override '{dll}={mode}'");
            self.log(self.status.clone());
            return;
        }
        if let Some(existing) = self
            .tweaks
            .dll_overrides
            .iter_mut()
            .find(|entry| entry.dll.eq_ignore_ascii_case(dll))
        {
            existing.mode = mode.to_string();
        } else {
            self.tweaks.dll_overrides.push(entry);
        }
        self.tweaks_dirty = true;
        self.save_tweaks();
    }

    pub fn remove_dll_override(&mut self, index: usize) {
        if index >= self.tweaks.dll_overrides.len() {
            return;
        }
        self.tweaks.dll_overrides.remove(index);
        self.tweaks_dirty = true;
        self.save_tweaks();
    }

    /// Add an environment variable to the selected game and persist it.
    pub fn add_env_var(&mut self, key: &str, value: &str) {
        let key = key.trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
        {
            self.status = format!("invalid environment key '{key}'");
            self.log(self.status.clone());
            return;
        }
        let Some(mut game) = self.selected_game().cloned() else {
            self.status = "no game selected".to_string();
            return;
        };
        let id = game.id.clone();
        game.env.insert(key.to_string(), value.to_string());
        self.save_profile(game);
        let saved = self
            .selected_game()
            .map(|game| game.env.get(key) == Some(&value.to_string()))
            .unwrap_or(false);
        if saved {
            self.status = format!("environment {key} set on {id}");
        }
    }

    pub fn remove_env_var(&mut self, key: &str) {
        let key = key.trim();
        let Some(mut game) = self.selected_game().cloned() else {
            self.status = "no game selected".to_string();
            return;
        };
        let id = game.id.clone();
        if game.env.remove(key).is_none() {
            return;
        }
        self.save_profile(game);
        self.status = format!("environment {key} removed from {id}");
    }

    /// Collect a fresh telemetry snapshot and reset the poll throttle.
    pub fn refresh_telemetry(&mut self) {
        self.telemetry = telemetry::collect();
        self.refresh_container_statuses();
        self.last_telemetry = Instant::now();
    }

    /// Log lines matching the active filter, newest first, at most 500.
    pub fn filtered_log(&self) -> Vec<&str> {
        self.log
            .iter()
            .rev()
            .filter(|line| self.log_filter.matches(line.as_str()))
            .take(500)
            .map(|line| line.as_str())
            .collect()
    }

    /// Indices of games matching the search box (empty search = all).
    pub fn filtered_games(&self) -> Vec<usize> {
        let query = self.search.trim().to_ascii_lowercase();
        if query.is_empty() {
            return (0..self.games.len()).collect();
        }
        self.games
            .iter()
            .enumerate()
            .filter(|(_, game)| {
                game.id.to_ascii_lowercase().contains(&query)
                    || game.title.to_ascii_lowercase().contains(&query)
                    || game
                        .description
                        .as_deref()
                        .map(|description| description.to_ascii_lowercase().contains(&query))
                        .unwrap_or(false)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// Indices of containers matching the search box (empty search = all).
    pub fn filtered_containers(&self) -> Vec<usize> {
        let query = self.container_search.trim().to_ascii_lowercase();
        if query.is_empty() {
            return (0..self.containers.len()).collect();
        }
        self.containers
            .iter()
            .enumerate()
            .filter(|(_, container)| {
                container.name.to_ascii_lowercase().contains(&query)
                    || container.arch.as_str().contains(&query)
                    || container
                        .windows_version
                        .as_deref()
                        .map(|version| version.to_ascii_lowercase().contains(&query))
                        .unwrap_or(false)
                    || container
                        .default_driver
                        .as_deref()
                        .map(|driver| driver.to_ascii_lowercase().contains(&query))
                        .unwrap_or(false)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// Indices of drivers matching the search box (empty search = all).
    pub fn filtered_drivers(&self) -> Vec<usize> {
        let query = self.driver_search.trim().to_ascii_lowercase();
        if query.is_empty() {
            return (0..self.drivers.len()).collect();
        }
        self.drivers
            .iter()
            .enumerate()
            .filter(|(_, driver)| {
                driver.name.to_ascii_lowercase().contains(&query)
                    || driver.kind.as_str().contains(&query)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// Runner dropdown choices as `(display label, raw runner name)`.
    ///
    /// The label carries the detected architecture and Box64 wrapper, while
    /// the raw name is what gets stored in the launch options.
    pub fn runner_choices(&self) -> Vec<(String, String)> {
        let mut choices = vec![("system".to_string(), "system".to_string())];
        for info in &self.runners {
            if choices.iter().any(|(_, value)| value == &info.name) {
                continue;
            }
            choices.push((info.display_label(), info.name.clone()));
        }
        if tdeck_core::runners::which("proton").is_some()
            && !choices
                .iter()
                .any(|(_, value)| value.eq_ignore_ascii_case("proton"))
        {
            choices.push(("proton".to_string(), "proton".to_string()));
        }
        choices
    }

    /// Driver dropdown choices. Installed directory names are kept verbatim.
    pub fn driver_choices(&self) -> Vec<String> {
        let mut names = vec!["system".to_string()];
        for driver in &self.drivers {
            if !names.iter().any(|existing| existing == &driver.name) {
                names.push(driver.name.clone());
            }
        }
        names
    }

    /// DXVK dropdown choices: `none` plus every installed release directory.
    pub fn dxvk_choices(&self) -> Vec<String> {
        let mut names = vec!["none".to_string()];
        for profile in &self.dxvk_profiles {
            if !names.iter().any(|existing| existing == &profile.name) {
                names.push(profile.name.clone());
            }
        }
        names
    }

    /// Highlight a container by index, clamped to the available range.
    pub fn select_container(&mut self, index: usize) {
        let index = index.min(self.containers.len().saturating_sub(1));
        if index != self.selected_container {
            self.delete_confirm = None;
        }
        self.selected_container = index;
        // Re-read the highlighted container so the launch combos show values
        // written outside the GUI, while keeping the scanned game count.
        if let Some(current) = self.containers.get(index) {
            let name = current.name.clone();
            let game_count = current.game_count;
            if let Ok(mut fresh) = load_container(&self.paths, &name) {
                fresh.game_count = game_count;
                self.containers[index] = fresh;
            }
        }
        self.sync_launch_options();
    }

    /// Copy the selected container's persisted defaults into the launch editor.
    pub fn sync_launch_options(&mut self) {
        self.launch_options = self
            .selected_container_info()
            .map(|container| ContainerLaunchOptions {
                runner: container.default_runner.clone(),
                driver: container.default_driver.clone(),
                dxvk: container.default_dxvk.clone(),
                resolution: container.default_resolution.clone(),
                x11_backend: container.default_x11_backend,
                extra_env: BTreeMap::new(),
            })
            .unwrap_or_default();
    }

    pub fn selected_container_info(&self) -> Option<&tdeck_core::ContainerInfo> {
        self.containers.get(self.selected_container)
    }

    /// Launch options for a Quick Test run, optionally adding the DXVK HUD.
    pub fn ad_hoc_options(&self) -> ContainerLaunchOptions {
        let mut options = self.launch_options.clone();
        options.extra_env.clear();
        if self.benchmark_hud {
            options
                .extra_env
                .insert("DXVK_HUD".to_string(), "fps,gpuload,devinfo".to_string());
        }
        options
    }

    /// Name of the driver highlighted in Drivers & Hub.
    pub fn selected_driver_name(&self) -> Option<&str> {
        self.drivers
            .get(self.selected_driver)
            .map(|driver| driver.name.as_str())
    }

    /// Run the Quick Test executable in the selected container on a worker.
    pub fn run_ad_hoc_exe(&mut self) {
        if self.task_busy() || self.launching {
            let message = "a background task is already running".to_string();
            self.status = message.clone();
            self.ad_hoc_status = message;
            return;
        }
        let exe = self.ad_hoc_exe.trim().to_string();
        if exe.is_empty() {
            let message = "enter an .exe path".to_string();
            self.status = message.clone();
            self.ad_hoc_status = message;
            return;
        }
        let Some(container) = self
            .selected_container_info()
            .map(|container| container.name.clone())
        else {
            let message = "no container selected".to_string();
            self.status = message.clone();
            self.ad_hoc_status = message;
            return;
        };
        let paths = self.paths.clone();
        let session = self.session.clone();
        let options = self.ad_hoc_options();
        let Some(guard) = self.task_lock.try_lock() else {
            let message = "a background task is already running".to_string();
            self.status = message.clone();
            self.ad_hoc_status = message;
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.task_failed = false;
        self.clear_download_progress();
        self.task_label = format!("ad-hoc: {exe}");
        self.task_rx = Some(rx);
        let message = format!("running {exe} in '{container}'");
        self.ad_hoc_status = message.clone();
        self.status = message;
        self.log(format!("-- ad-hoc exe: {exe} in {container} --"));

        std::thread::spawn(move || {
            let _guard = guard;
            let log_tx = tx.clone();
            let mut log = move |line: &str| {
                let _ = log_tx.send(TaskEvent::Log(line.to_string()));
            };
            let result = run_ad_hoc_exe_with(
                &paths,
                &container,
                Path::new(&exe),
                &session,
                &options,
                &mut log,
            );
            let result = match result {
                Ok(status) => {
                    let message = format!("ad-hoc '{exe}' exited with {status}");
                    if status.success() {
                        Ok(message)
                    } else {
                        log(&message);
                        Err(message)
                    }
                }
                Err(err) => {
                    let message = format!("ad-hoc launch failed: {err}");
                    log(&message);
                    Err(message)
                }
            };
            let _ = tx.send(TaskEvent::Done(result));
        });
    }

    /// Probe the highlighted driver's Vulkan ICD on a worker thread.
    pub fn test_selected_driver_icd(&mut self) {
        if self.task_busy() {
            self.status = "a background task is already running".to_string();
            return;
        }
        let Some(name) = self.selected_driver_name().map(str::to_string) else {
            self.status = "no driver selected".to_string();
            return;
        };
        let paths = self.paths.clone();
        let Some(guard) = self.task_lock.try_lock() else {
            self.status = "a background task is already running".to_string();
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.task_failed = false;
        self.clear_download_progress();
        self.task_label = format!("driver test: {name}");
        self.task_rx = Some(rx);
        self.status = format!("testing Vulkan ICD '{name}'...");
        self.log(format!("-- driver test: {name} --"));

        std::thread::spawn(move || {
            let _guard = guard;
            let result = test_driver_icd(&paths, &name);
            match result {
                Ok(report) => {
                    let summary = format!(
                        "driver '{}' {} (icd {}, library {}, vulkaninfo {})",
                        report.name,
                        if report.ok { "OK" } else { "FAILED" },
                        report.icd_ok,
                        report.library_ok,
                        report.vulkaninfo_ok
                    );
                    let _ = tx.send(TaskEvent::DriverTest(report));
                    let _ = tx.send(TaskEvent::Done(Ok(summary)));
                }
                Err(err) => {
                    let message = format!("driver test failed: {err}");
                    let _ = tx.send(TaskEvent::Log(message.clone()));
                    let _ = tx.send(TaskEvent::Done(Err(message)));
                }
            }
        });
    }

    /// Cached status for a container; a missing entry is "not running".
    pub fn container_status(&self, index: usize) -> ContainerStatus {
        self.container_statuses
            .get(index)
            .copied()
            .unwrap_or_default()
    }

    /// Refresh the cached running state of every container.
    pub fn refresh_container_statuses(&mut self) {
        let names: Vec<String> = self
            .containers
            .iter()
            .map(|container| container.name.clone())
            .collect();
        self.container_statuses = names
            .iter()
            .map(|name| container_status(&self.paths, name).unwrap_or_default())
            .collect();
    }

    pub fn selected_container_defaults(&self) -> Option<ContainerDefaults> {
        self.selected_container_info()
            .map(ContainerDefaults::from_info)
    }

    /// Store the launch defaults for the selected container.
    pub fn save_container_defaults(
        &mut self,
        driver: Option<String>,
        dxvk: Option<String>,
        resolution: Option<String>,
        preset: Option<PerfPreset>,
        runner: Option<String>,
        x11_backend: Option<X11Backend>,
    ) {
        let Some(name) = self
            .selected_container_info()
            .map(|container| container.name.clone())
        else {
            self.status = "no container selected".to_string();
            return;
        };
        let mut defaults = self
            .selected_container_info()
            .map(ContainerDefaults::from_info)
            .unwrap_or_default();
        defaults.driver = normalize_optional(driver);
        defaults.dxvk = normalize_optional(dxvk);
        defaults.resolution = normalize_optional(resolution);
        defaults.perf_preset = preset;
        defaults.x11_backend = x11_backend;
        let runner = normalize_runner(runner);
        let runner_result = set_container_runner(&self.paths, &name, runner.as_deref());
        let defaults_result = set_container_defaults(&self.paths, &name, &defaults);
        let outcome = match (runner_result, defaults_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(err), _) => Err(format!("could not save runner for '{name}': {err}")),
            (_, Err(err)) => Err(format!("could not save defaults for '{name}': {err}")),
        };
        match outcome {
            Ok(()) => {
                let message = format!("container '{name}' defaults saved");
                self.log(message.clone());
                self.status = message;
            }
            Err(message) => {
                self.log(message.clone());
                self.status = message;
            }
        }
        self.refresh();
        self.sync_launch_options();
    }

    /// Open the selected container's virtual Wine desktop on a worker thread.
    pub fn launch_selected_container_desktop(&mut self) {
        if self.task_busy() {
            self.status = "a background task is already running".to_string();
            return;
        }
        let Some(name) = self
            .selected_container_info()
            .map(|container| container.name.clone())
        else {
            self.status = "no container selected".to_string();
            return;
        };
        self.spawn_container_launch(name, None);
    }

    /// Run one Wine built-in program in the selected container.
    pub fn launch_selected_container_tool(&mut self, tool: ContainerTool) {
        if self.task_busy() {
            self.status = "a background task is already running".to_string();
            return;
        }
        let Some(name) = self
            .selected_container_info()
            .map(|container| container.name.clone())
        else {
            self.status = "no container selected".to_string();
            return;
        };
        self.spawn_container_launch(name, Some(tool));
    }

    fn spawn_container_launch(&mut self, name: String, tool: Option<ContainerTool>) {
        let paths = self.paths.clone();
        let session = self.session.clone();
        let options = self.launch_options.clone();
        let Some(guard) = self.task_lock.try_lock() else {
            self.status = "a background task is already running".to_string();
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.task_failed = false;
        self.clear_download_progress();
        self.task_label = format!("container: {name}");
        self.task_rx = Some(rx);
        let target = tool.map(ContainerTool::label).unwrap_or("desktop");
        self.log(format!("-- container {name}: {target} --"));
        self.status = format!("running {target} in '{name}'");

        std::thread::spawn(move || {
            let _guard = guard;
            let log_tx = tx.clone();
            let mut log = move |line: &str| {
                let _ = log_tx.send(TaskEvent::Log(line.to_string()));
            };
            let runner = options.runner.as_deref().unwrap_or("system");
            log(&format!(
                "starting {target} for container '{name}' (runner {runner})"
            ));
            let result = match tool {
                Some(tool) => {
                    launch_container_tool_with(&paths, &name, tool, &session, &options, &mut log)
                }
                None => launch_container_desktop_with(&paths, &name, &session, &options, &mut log),
            };
            let result = match result {
                Ok(status) => {
                    let message = format!("container '{name}' exited with {status}");
                    if status.success() {
                        Ok(message)
                    } else {
                        log(&message);
                        Err(message)
                    }
                }
                Err(err) => {
                    let mut message = format!("launch failed: {err}");
                    let lowered = err.to_string().to_ascii_lowercase();
                    if lowered.contains("runner") && lowered.contains("not found") {
                        message.push_str(
                            " (install a runner from the Remote Hub or use the system runner)",
                        );
                    }
                    log(&message);
                    Err(message)
                }
            };
            let _ = tx.send(TaskEvent::Done(result));
        });
    }

    /// Stop the selected container's Wine processes.
    pub fn kill_selected_container(&mut self) {
        let Some(name) = self
            .selected_container_info()
            .map(|container| container.name.clone())
        else {
            self.status = "no container selected".to_string();
            return;
        };
        match kill_container(&self.paths, &name) {
            Ok(()) => {
                let message = format!("container '{name}' stopped");
                self.kill_status = message.clone();
                self.log(message.clone());
                self.status = message;
            }
            Err(err) => {
                let message = format!("could not stop container '{name}': {err}");
                self.kill_status = message.clone();
                self.log(message.clone());
                self.status = message;
            }
        }
        self.refresh();
        // The list scans /proc again so the row drops RUNNING immediately.
        self.refresh_container_statuses();
    }

    pub fn selected_tweaks(&self) -> &Tweaks {
        &self.tweaks
    }

    pub fn selected_tweaks_mut(&mut self) -> &mut Tweaks {
        &mut self.tweaks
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
                    "Executable accepts C:/Games/foo.exe or a path inside drive_c.".to_string(),
                    "The profile id is derived from the title.".to_string(),
                ],
            ),
            FormKind::NewContainer => FormState::new(
                kind,
                "New container",
                vec![
                    ("Name".to_string(), String::new()),
                    ("Arch".to_string(), "win64".to_string()),
                    ("Driver".to_string(), "system".to_string()),
                    ("Runner".to_string(), "system".to_string()),
                ],
                vec![
                    "Arch is win32 or win64.".to_string(),
                    "Driver is a dropdown of installed drivers; system uses the host Vulkan setup."
                        .to_string(),
                    "Runner is a dropdown of installed runners; system uses the host Wine."
                        .to_string(),
                ],
            ),
            FormKind::Import => FormState::new(
                kind,
                "Import component",
                vec![("Path".to_string(), String::new())],
                vec![
                    "Path to a driver, runner, DXVK release or supported archive.".to_string(),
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
                    "Use a builtin name (Turnip, DXVK, Wine-GE), owner/repo or a URL.".to_string(),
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
                        "Env uses KEY=VALUE entries separated by ';' or newlines.".to_string(),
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
                    if self.task_busy() {
                        modal.error = Some("a background task is already running".to_string());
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

    fn finish_new_container(&mut self, values: &[String]) -> std::result::Result<String, String> {
        let name = text(values, 0);
        if name.is_empty() {
            return Err("a container name is required".to_string());
        }
        let arch = parse_arch(&default_text(values, 1, "win64"))?;
        let driver = normalize_system(values.get(2).cloned());
        let runner = normalize_system(values.get(3).cloned());
        let driver_label = driver.clone().unwrap_or_else(|| "system".to_string());
        let runner_label = runner.clone().unwrap_or_else(|| "system".to_string());
        let info = create_container_with(&self.paths, &name, arch, driver, runner)
            .map_err(|err| err.to_string())?;
        Ok(format!(
            "created container '{}' ({}, driver {driver_label}, runner {runner_label})",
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

    /// Delete the highlighted container; games using it move to `default`.
    pub fn delete_selected_container(&mut self, force: bool) {
        let Some(container) = self.containers.get(self.selected_container).cloned() else {
            self.status = "no container selected".to_string();
            return;
        };
        match delete_container(&self.paths, &container.name, force, &self.games) {
            Ok(()) => {
                let message = format!("deleted container '{}'", container.name);
                self.log(message.clone());
                self.status = message;
                self.delete_confirm = None;
                self.refresh();
            }
            Err(err) => {
                self.status = format!("could not delete container '{}': {err}", container.name);
                self.log(self.status.clone());
            }
        }
    }

    /// First click on Delete: remember the container and ask for confirmation.
    pub fn request_delete_selected_container(&mut self) {
        let Some(name) = self
            .selected_container_info()
            .map(|container| container.name.clone())
        else {
            self.delete_confirm = None;
            self.status = "no container selected".to_string();
            return;
        };
        self.delete_confirm = Some(name.clone());
        self.status = format!(
            "click Delete again to remove '{name}' (games will move to the default container)"
        );
    }

    /// Cancel a pending container deletion.
    pub fn cancel_delete_selected_container(&mut self) {
        self.delete_confirm = None;
        self.status = "delete cancelled".to_string();
    }

    /// Second click on Delete: remove the pending container.
    pub fn confirm_delete_selected_container(&mut self) {
        let Some(name) = self.delete_confirm.take() else {
            self.status = "no delete pending".to_string();
            return;
        };
        let selected = self
            .selected_container_info()
            .map(|container| container.name.clone());
        if selected.as_deref() != Some(name.as_str()) {
            self.status = format!("selection changed; cancelled delete of '{name}'");
            return;
        }
        self.delete_selected_container(false);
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
                self.pending_game_delete = None;
                self.refresh();
            }
            Err(err) => {
                self.status = format!("could not delete game '{}': {err}", game.id);
                self.log(self.status.clone());
            }
        }
    }

    /// First click on Delete: remember the selected game and ask to confirm.
    pub fn request_delete_selected_game(&mut self) {
        let Some((id, title)) = self
            .selected_game()
            .map(|game| (game.id.clone(), game.title.clone()))
        else {
            self.pending_game_delete = None;
            self.status = "no game selected".to_string();
            return;
        };
        self.pending_game_delete = Some(id);
        self.status = format!("delete game '{title}'?");
    }

    /// Cancel a pending game deletion.
    pub fn cancel_delete_selected_game(&mut self) {
        self.pending_game_delete = None;
        self.status = "delete cancelled".to_string();
    }

    /// Second click on Delete: remove the game profile awaiting confirmation.
    pub fn confirm_delete_selected_game(&mut self) {
        let Some(id) = self.pending_game_delete.take() else {
            self.status = "no delete pending".to_string();
            return;
        };
        let Some(game) = self.games.iter().find(|game| game.id == id).cloned() else {
            self.status = "game disappeared before delete".to_string();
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
        if self.task_busy() {
            self.status = "a background task is already running".to_string();
            return;
        }
        let paths = self.paths.clone();
        let Some(guard) = self.task_lock.try_lock() else {
            self.status = "a background task is already running".to_string();
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.task_failed = false;
        self.clear_download_progress();
        self.task_rx = Some(rx);
        self.log("-- discovery --");
        self.status = "scanning for components...".to_string();

        std::thread::spawn(move || {
            let _guard = guard;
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
                        let imported = report.items.iter().filter(|item| item.imported).count();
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
        if self.task_busy() {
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
        let Some(guard) = self.task_lock.try_lock() else {
            self.status = "a background task is already running".to_string();
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.task_failed = false;
        self.clear_download_progress();
        self.task_label = format!("hub: {query}");
        self.task_rx = Some(rx);
        self.hub_error = None;
        self.hub_status = format!("installing {query} (latest)...");
        self.log(format!("-- hub: {query} --"));
        self.status = format!("resolving {query}...");

        std::thread::spawn(move || {
            let _guard = guard;
            let log_tx = tx.clone();
            let mut log = move |line: &str| {
                let _ = log_tx.send(TaskEvent::Log(line.to_string()));
            };
            let progress_tx = tx.clone();
            let mut on_progress = move |progress: DownloadProgress| {
                let _ = progress_tx.send(TaskEvent::Progress(progress));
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
                        .install_from_hub_with_progress(
                            &source,
                            None,
                            None,
                            &mut log,
                            &mut on_progress,
                        )
                        .map_err(|err| err.to_string())?
                } else if query.starts_with("http://") || query.starts_with("https://") {
                    client
                        .download_url_with_progress(
                            &query,
                            None,
                            Some(kind),
                            &mut log,
                            &mut on_progress,
                        )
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
                        .install_from_hub_with_progress(
                            &source,
                            None,
                            None,
                            &mut log,
                            &mut on_progress,
                        )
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

    /// Select the source whose releases are browsed in the Remote Hub modal.
    pub fn select_hub_source(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let changed = self.hub_selected_source.as_deref() != Some(name);
        self.hub_selected_source = Some(name.to_string());
        if changed {
            self.hub_versions.clear();
            self.hub_version_index = 0;
            self.hub_error = None;
            self.hub_status = format!("selected {name}; fetch versions to browse releases");
        }
    }

    /// The hub source currently selected for release browsing.
    pub fn selected_hub_source(&self) -> Option<&HubSource> {
        let name = self.hub_selected_source.as_deref()?;
        self.hub_sources
            .iter()
            .find(|source| source.name.eq_ignore_ascii_case(name))
    }

    /// Highlight a fetched release, clamped to the available range.
    pub fn select_hub_version(&mut self, index: usize) {
        if self.hub_versions.is_empty() {
            self.hub_version_index = 0;
            return;
        }
        self.hub_version_index = index.min(self.hub_versions.len() - 1);
    }

    pub fn selected_hub_release(&self) -> Option<&ReleaseVersion> {
        self.hub_versions.get(self.hub_version_index)
    }

    pub fn selected_hub_tag(&self) -> Option<&str> {
        self.selected_hub_release()
            .map(|release| release.tag.as_str())
    }

    /// Source and tag used by the next pinned install.
    ///
    /// Pure so the GUI tests can verify the selected tag without a network.
    pub fn selected_hub_install_request(&self) -> std::result::Result<(HubSource, String), String> {
        let source = self
            .selected_hub_source()
            .cloned()
            .ok_or_else(|| "select a hub source first".to_string())?;
        let tag = self.selected_hub_tag().map(str::to_string).ok_or_else(|| {
            format!(
                "fetch versions for '{}' and choose a release first",
                source.name
            )
        })?;
        Ok((source, tag))
    }

    /// Fetch up to 15 releases for the selected source on a worker thread.
    pub fn fetch_hub_versions(&mut self) {
        if self.task_busy() {
            self.hub_error = Some("a background task is already running".to_string());
            return;
        }
        let Some(source) = self.selected_hub_source().cloned() else {
            self.hub_error = Some("select a hub source first".to_string());
            return;
        };
        let paths = self.paths.clone();
        let Some(guard) = self.task_lock.try_lock() else {
            self.hub_error = Some("a background task is already running".to_string());
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.task_failed = false;
        self.clear_download_progress();
        self.task_label = format!("hub versions: {}", source.name);
        self.task_rx = Some(rx);
        self.hub_error = None;
        self.hub_status = format!("fetching releases for {}...", source.name);
        self.log(format!("-- hub versions: {} --", source.name));

        std::thread::spawn(move || {
            let _guard = guard;
            let log_tx = tx.clone();
            let log = move |line: &str| {
                let _ = log_tx.send(TaskEvent::Log(line.to_string()));
            };
            let client = HubClient::new(&paths);
            let result = client.fetch_source_releases(&source, 15);
            let message = match result {
                Ok(releases) => {
                    log(&format!(
                        "{} release(s) for {}",
                        releases.len(),
                        source.name
                    ));
                    for release in &releases {
                        log(&release_label(release));
                    }
                    let count = releases.len();
                    let _ = tx.send(TaskEvent::Releases(releases));
                    Ok(format!("fetched {count} release(s) for {}", source.name))
                }
                Err(err) => {
                    let message = format!("could not fetch versions for {}: {err}", source.name);
                    log(&message);
                    Err(message)
                }
            };
            let _ = tx.send(TaskEvent::Done(message));
        });
    }

    /// Install the highlighted release of the selected source.
    pub fn install_selected_hub_version(&mut self) {
        if self.task_busy() {
            self.hub_error = Some("a background task is already running".to_string());
            return;
        }
        match self.selected_hub_install_request() {
            Ok((source, tag)) => self.start_hub_install(source, Some(tag)),
            Err(err) => {
                self.hub_error = Some(err.clone());
                self.status = err;
            }
        }
    }

    /// Shared background worker for pinned and latest hub installs.
    fn start_hub_install(&mut self, source: HubSource, version: Option<String>) {
        if self.task_busy() {
            self.hub_error = Some("a background task is already running".to_string());
            return;
        }
        let paths = self.paths.clone();
        let Some(guard) = self.task_lock.try_lock() else {
            self.hub_error = Some("a background task is already running".to_string());
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.task_failed = false;
        self.clear_download_progress();
        self.task_label = format!("hub: {}", source.name);
        self.task_rx = Some(rx);
        self.hub_error = None;
        let version_label = version.as_deref().unwrap_or("latest");
        self.hub_status = format!("installing {} ({version_label})...", source.name);
        self.log(format!("-- hub: {} ({version_label}) --", source.name));

        std::thread::spawn(move || {
            let _guard = guard;
            let log_tx = tx.clone();
            let mut log = move |line: &str| {
                let _ = log_tx.send(TaskEvent::Log(line.to_string()));
            };
            let progress_tx = tx.clone();
            let mut on_progress = move |progress: DownloadProgress| {
                let _ = progress_tx.send(TaskEvent::Progress(progress));
            };
            let client = HubClient::new(&paths);
            let result = client
                .install_from_hub_with_progress(
                    &source,
                    version.as_deref(),
                    None,
                    &mut log,
                    &mut on_progress,
                )
                .map(|installed| {
                    format!(
                        "installed {} '{}'",
                        hub_kind_label(installed.kind),
                        installed.name
                    )
                })
                .map_err(|err| err.to_string());
            let _ = tx.send(TaskEvent::Done(result));
        });
    }

    /// Drop any live or lingering download progress from a previous task.
    fn clear_download_progress(&mut self) {
        self.download_progress = None;
        self.download_progress_done_at = None;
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

        self.log(format!("-- launching {title} ({game_id}) --"));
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
        if self.last_telemetry.elapsed() >= Duration::from_secs(1) {
            self.refresh_telemetry();
        }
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
                            self.status = format!("launch failed: {err}");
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
                self.log
                    .push("launch worker stopped unexpectedly".to_string());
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
                TaskEvent::Releases(releases) => {
                    self.hub_version_index = 0;
                    self.hub_status = format!("{} release(s) loaded", releases.len());
                    self.hub_versions = releases;
                }
                TaskEvent::Progress(progress) => {
                    self.download_progress_done_at = if progress.stage.eq_ignore_ascii_case("done")
                    {
                        Some(Instant::now())
                    } else {
                        None
                    };
                    self.download_progress = Some(progress);
                }
                TaskEvent::DriverTest(report) => {
                    let summary = format!(
                        "driver '{}' {}",
                        report.name,
                        if report.ok { "OK" } else { "FAILED" }
                    );
                    self.driver_test_driver = report.name.clone();
                    self.driver_test = Some(report);
                    self.log(summary);
                }
                TaskEvent::Done(result) => {
                    done = true;
                    self.task_lock.force_unlock();
                    let hub_task = self.task_label.starts_with("hub");
                    let ad_hoc_task = self.task_label.starts_with("ad-hoc");
                    let failed = result.is_err();
                    match result {
                        Ok(message) => {
                            self.task_failed = false;
                            self.log(message.clone());
                            self.status = message.clone();
                            if ad_hoc_task {
                                self.ad_hoc_status = message.clone();
                            }
                            if hub_task {
                                self.hub_status = message;
                                self.hub_error = None;
                            }
                        }
                        Err(err) => {
                            self.task_failed = true;
                            self.status = format!("task failed: {err}");
                            self.log.push(format!("task failed: {err}"));
                            if ad_hoc_task {
                                self.ad_hoc_status = err.clone();
                            }
                            if hub_task {
                                self.hub_error = Some(err);
                            }
                        }
                    }
                    if failed {
                        self.clear_download_progress();
                    } else if let Some(progress) = self.download_progress.as_mut() {
                        progress.stage = "Done".to_string();
                        if progress.total_bytes.is_some() {
                            progress.percent = Some(100.0);
                        }
                        self.download_progress_done_at = Some(Instant::now());
                    }
                }
            }
        }

        if done || disconnected {
            self.task_rx = None;
            let hub_task = self.task_label.starts_with("hub");
            self.task_label.clear();
            if disconnected && !done {
                self.task_lock.force_unlock();
                self.task_failed = true;
                self.clear_download_progress();
                self.log("background worker stopped unexpectedly");
                if hub_task {
                    self.hub_error = Some("hub worker stopped unexpectedly".to_string());
                }
            }
        }
        if let Some(done_at) = self.download_progress_done_at {
            if done_at.elapsed() >= DOWNLOAD_PROGRESS_LINGER {
                self.clear_download_progress();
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
                self.status = format!("{title} -> driver {driver}");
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
                self.status = format!("{title} -> container {container}");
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
                self.status = format!("{title} -> DXVK {shown}");
                self.log(format!("{title}: DXVK set to {shown}"));
            }
            Err(err) => self.status = format!("could not save profile: {err}"),
        }
    }

    /// Point the selected game at another runner and persist the TOML.
    ///
    /// `None` stores the implicit system runner (`wine`), matching
    /// [`tdeck_core::runners::resolve`].
    pub fn set_runner(&mut self, runner: Option<&str>) {
        if self.selected >= self.games.len() {
            return;
        }
        let title = self.games[self.selected].title.clone();
        self.games[self.selected].runner = runner.unwrap_or("wine").to_string();
        let shown = runner.unwrap_or("system");
        match save_game(&self.paths.games_dir(), &self.games[self.selected]) {
            Ok(_) => {
                self.status = format!("{title} -> runner {shown}");
                self.log(format!("{title}: runner set to {shown}"));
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

/// Trim an optional string and treat empty input as unset.
fn normalize_optional(value: Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Empty or `system` (any case) mean the implicit host default.
fn normalize_system(value: Option<String>) -> Option<String> {
    normalize_optional(value).filter(|value| !value.eq_ignore_ascii_case("system"))
}

/// `system` and `wine` both mean the implicit system Wine runner.
fn normalize_runner(value: Option<String>) -> Option<String> {
    normalize_optional(value).filter(|value| {
        !value.eq_ignore_ascii_case("system") && !value.eq_ignore_ascii_case("wine")
    })
}

fn parse_arch(raw: &str) -> std::result::Result<WineArch, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "win64" => Ok(WineArch::Win64),
        "win32" => Ok(WineArch::Win32),
        other => Err(format!(
            "unknown architecture '{other}'; use win32 or win64"
        )),
    }
}

fn parse_hub_kind(raw: &str) -> std::result::Result<HubKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "driver" => Ok(HubKind::Driver),
        "runner" | "wine" => Ok(HubKind::Runner),
        "dxvk" | "vkd3d" => Ok(HubKind::Dxvk),
        other => Err(format!(
            "unknown hub kind '{other}'; use driver, runner or dxvk"
        )),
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

/// Combo label for one release: tag plus its suitable asset names.
///
/// Box64 releases without a published asset fall back to a source build, so
/// they are shown as `(source build)`.
pub fn release_label(release: &ReleaseVersion) -> String {
    if release.assets.is_empty() {
        return format!("{} (source build)", release.tag);
    }
    let assets = release
        .assets
        .iter()
        .map(|asset| asset.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!("{} | {assets}", release.tag)
}

pub fn hub_kind_label(kind: HubKind) -> &'static str {
    match kind {
        HubKind::Driver => "driver",
        HubKind::Runner => "runner",
        HubKind::Dxvk => "dxvk",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tdeck_core::config::load_games_report;
    use tdeck_core::containers::{create_container, load_container};
    use tdeck_core::{set_container_env, set_container_tweaks, GameConfig, WineArch};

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

    fn write_elf(path: &Path, machine: u16) {
        let mut header = [0u8; 20];
        header[..4].copy_from_slice(b"\x7fELF");
        header[18..20].copy_from_slice(&machine.to_le_bytes());
        std::fs::write(path, header).unwrap();
    }

    fn add_runner(state: &GuiState, name: &str, machine: u16, with_box64: bool) {
        let dir = state.paths.runners_dir().join(name);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        write_elf(&dir.join("bin/wine"), machine);
        if with_box64 {
            let box64 = state.paths.runners_dir().join("box64-v0.3.6/bin");
            std::fs::create_dir_all(&box64).unwrap();
            write_elf(&box64.join("box64"), 0xB7);
        }
    }

    fn release(tag: &str, assets: &[&str]) -> ReleaseVersion {
        ReleaseVersion {
            tag: tag.to_string(),
            published_at: None,
            assets: assets
                .iter()
                .map(|name| tdeck_core::hub::ReleaseAsset {
                    name: (*name).to_string(),
                    url: format!("https://example.invalid/{name}"),
                    size: None,
                })
                .collect(),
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
    fn changing_runner_persists_and_can_be_reset() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        state.set_runner(Some("hangover-termux"));
        assert_eq!(state.games[0].runner, "hangover-termux");
        assert!(state.status.contains("runner hangover-termux"));
        let (games, _) = load_games_report(&state.paths.games_dir());
        assert_eq!(games[0].runner, "hangover-termux");

        state.set_runner(None);
        assert_eq!(state.games[0].runner, "wine");
        assert!(state.status.contains("runner system"));
        let (games, _) = load_games_report(&state.paths.games_dir());
        assert_eq!(games[0].runner, "wine");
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
    fn confirming_container_delete_moves_games_to_default() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "legacy", WineArch::Win64).unwrap();
        let mut game = GameConfig::sample("demo");
        game.container = "legacy".to_string();
        save_game(&paths.games_dir(), &game).unwrap();
        let mut state = GuiState::new(paths).unwrap();
        let index = state
            .containers
            .iter()
            .position(|container| container.name == "legacy")
            .unwrap();
        state.select_container(index);

        state.request_delete_selected_container();
        assert_eq!(state.delete_confirm.as_deref(), Some("legacy"));
        state.confirm_delete_selected_container();
        assert!(state.delete_confirm.is_none());
        assert!(!state.paths.containers_dir().join("legacy").exists());
        let (games, _) = load_games_report(&state.paths.games_dir());
        let game = games.iter().find(|game| game.id == "demo").unwrap();
        assert_eq!(game.container, "default");
    }

    #[test]
    fn cancelling_container_delete_keeps_the_container() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "legacy", WineArch::Win64).unwrap();
        let mut game = GameConfig::sample("demo");
        game.container = "legacy".to_string();
        save_game(&paths.games_dir(), &game).unwrap();
        let mut state = GuiState::new(paths).unwrap();
        let index = state
            .containers
            .iter()
            .position(|container| container.name == "legacy")
            .unwrap();
        state.select_container(index);

        state.request_delete_selected_container();
        assert_eq!(state.delete_confirm.as_deref(), Some("legacy"));
        state.cancel_delete_selected_container();
        assert!(state.delete_confirm.is_none());
        assert!(state.paths.containers_dir().join("legacy").is_dir());
        let (games, _) = load_games_report(&state.paths.games_dir());
        let game = games.iter().find(|game| game.id == "demo").unwrap();
        assert_eq!(game.container, "legacy");
    }

    #[test]
    fn selecting_another_container_clears_a_pending_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "one", WineArch::Win64).unwrap();
        create_container(&paths, "two", WineArch::Win64).unwrap();
        let mut state = GuiState::new(paths).unwrap();
        let one = state
            .containers
            .iter()
            .position(|container| container.name == "one")
            .unwrap();
        let two = state
            .containers
            .iter()
            .position(|container| container.name == "two")
            .unwrap();
        state.select_container(one);
        state.request_delete_selected_container();
        state.select_container(two);
        assert!(state.delete_confirm.is_none());
    }

    #[test]
    fn new_container_modal_exposes_driver_and_runner_defaults() {
        let (_tmp, mut state) = state_with_games(&[]);
        state.open_modal(FormKind::NewContainer);
        let modal = state.modal.as_ref().expect("modal opened");
        assert_eq!(modal.fields.len(), 4);
        assert_eq!(modal.fields[0].0, "Name");
        assert_eq!(modal.fields[1].0, "Arch");
        assert_eq!(
            modal.fields[2],
            ("Driver".to_string(), "system".to_string())
        );
        assert_eq!(
            modal.fields[3],
            ("Runner".to_string(), "system".to_string())
        );
        assert!(modal.hints.iter().any(|hint| hint.contains("dropdown")));
    }

    #[test]
    fn new_container_with_system_driver_and_runner_has_no_defaults() {
        let (_tmp, mut state) = state_with_games(&[]);
        state.open_modal(FormKind::NewContainer);
        state.modal.as_mut().unwrap().fields[0].1 = "plain".to_string();
        state.submit_modal();
        assert!(state.modal.is_none());
        let created = state
            .containers
            .iter()
            .find(|container| container.name == "plain")
            .expect("container created");
        assert!(created.default_driver.is_none());
        assert!(created.default_runner.is_none());
        assert!(state.status.contains("driver system"));
        assert!(state.status.contains("runner system"));
    }

    #[test]
    fn new_container_persists_selected_driver_and_runner() {
        let (_tmp, mut state) = state_with_games(&[]);
        add_driver(&state, "turnip");
        add_runner(&state, "wine-builds-11.23", 0x3E, true);
        state.refresh();

        state.open_modal(FormKind::NewContainer);
        {
            let modal = state.modal.as_mut().unwrap();
            modal.fields[0].1 = "tuned".to_string();
            modal.fields[1].1 = "win64".to_string();
            modal.fields[2].1 = "turnip".to_string();
            modal.fields[3].1 = "wine-builds-11.23".to_string();
        }
        state.submit_modal();
        assert!(state.modal.is_none());

        let created = state
            .containers
            .iter()
            .find(|container| container.name == "tuned")
            .expect("container created");
        assert_eq!(created.default_driver.as_deref(), Some("turnip"));
        assert_eq!(created.default_runner.as_deref(), Some("wine-builds-11.23"));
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
    fn game_delete_requires_confirmation() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        let path = state.paths.games_dir().join("demo.toml");

        state.request_delete_selected_game();
        assert_eq!(state.pending_game_delete.as_deref(), Some("demo"));
        assert!(state.status.contains("delete game 'demo'?"));
        assert!(path.is_file());
        assert!(state.games.iter().any(|game| game.id == "demo"));

        state.confirm_delete_selected_game();
        assert!(state.pending_game_delete.is_none());
        assert!(!path.exists());
        assert!(!state.games.iter().any(|game| game.id == "demo"));
    }

    #[test]
    fn cancelling_game_delete_keeps_the_profile() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        let path = state.paths.games_dir().join("demo.toml");

        state.request_delete_selected_game();
        assert_eq!(state.pending_game_delete.as_deref(), Some("demo"));
        state.cancel_delete_selected_game();
        assert!(state.pending_game_delete.is_none());
        assert!(path.is_file());
        assert!(state.games.iter().any(|game| game.id == "demo"));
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
            modal.fields[2].1 =
                "BOX64_DYNAREC_BIGBLOCK=1; MESA_VK_WSI_PRESENT_MODE=mailbox".to_string();
        }
        state.submit_modal();
        let (games, _) = load_games_report(&state.paths.games_dir());
        let game = games.iter().find(|game| game.id == "demo").unwrap();
        assert_eq!(game.resolution, "1920x1080");
        assert_eq!(game.args, vec!["-skipIntro", "--fullscreen"]);
        assert_eq!(game.env.get("BOX64_DYNAREC_BIGBLOCK").unwrap(), "1");
        assert_eq!(game.env.get("MESA_VK_WSI_PRESENT_MODE").unwrap(), "mailbox");
    }

    #[test]
    fn discovery_worker_imports_a_driver_directory() {
        let (_tmp, mut state) = state_with_games(&[]);
        let source = tempfile::tempdir().unwrap();
        let driver = source.path().join("turnip-test");
        std::fs::create_dir_all(driver.join("lib")).unwrap();
        std::fs::write(driver.join("lib/libvulkan_freedreno.so"), b"ELF").unwrap();

        state.start_discovery(Some(driver.display().to_string()));
        assert!(state.task_busy());
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.task_busy() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            state.poll_launch();
        }
        assert!(!state.task_busy(), "discovery worker did not finish");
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
    fn panicking_worker_cannot_leave_the_task_lock_held() {
        let lock = tdeck_core::TaskLock::new();
        let guard = lock.try_lock().expect("task lock acquired");
        std::thread::spawn(move || {
            let _guard = guard;
            panic!("boom");
        })
        .join()
        .expect_err("worker panicked");
        assert!(!lock.is_busy());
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
        assert!(!state.task_busy());
    }

    #[test]
    fn window_toggles_and_layout_presets() {
        let (_tmp, mut state) = state_with_games(&[]);
        assert_eq!(state.windows, WindowVisibility::default());
        assert_eq!(state.layout, LayoutPreset::DefaultCockpit);

        state.toggle_window(WindowKind::Library);
        assert!(!state.windows.get(WindowKind::Library));
        state.set_window(WindowKind::Library, true);
        assert!(state.windows.get(WindowKind::Library));

        state.apply_layout(LayoutPreset::ContainersFocus);
        assert_eq!(state.layout, LayoutPreset::ContainersFocus);
        assert!(!state.windows.library);
        assert!(state.windows.modmenu);
        assert!(!state.windows.engine_room);
        assert!(state.windows.hangar);
        assert!(!state.windows.telemetry);

        state.apply_layout(LayoutPreset::FullTuning);
        assert_eq!(state.layout, LayoutPreset::FullTuning);
        assert!(state.windows.library);
        assert!(state.windows.modmenu);
        assert!(state.windows.engine_room);
        assert!(state.windows.hangar);
        assert!(state.windows.telemetry);

        state.apply_layout(LayoutPreset::DefaultCockpit);
        assert_eq!(state.layout, LayoutPreset::DefaultCockpit);
        assert!(state.windows.library);
        assert!(state.windows.modmenu);
        assert!(!state.windows.engine_room);
        assert!(state.windows.hangar);
        assert!(!state.windows.telemetry);

        assert_eq!(LayoutPreset::ALL.len(), 3);
        assert_eq!(WindowKind::ALL.len(), 5);
    }

    #[test]
    fn layout_and_window_labels() {
        assert_eq!(LayoutPreset::DefaultCockpit.label(), "Default Cockpit");
        assert_eq!(LayoutPreset::ContainersFocus.label(), "Containers Focus");
        assert_eq!(LayoutPreset::FullTuning.label(), "Full Tuning");

        assert_eq!(WindowKind::Library.label(), "Quick Test & Games");
        assert_eq!(WindowKind::ModMenu.label(), "Drivers & Hub");
        assert_eq!(WindowKind::EngineRoom.label(), "Advanced Overrides");
        assert_eq!(WindowKind::Hangar.label(), "Containers");
        assert_eq!(WindowKind::Telemetry.label(), "Logs");

        let visibility = LayoutPreset::DefaultCockpit.visibility();
        assert!(visibility.library && visibility.hangar && visibility.modmenu);
        assert!(!visibility.engine_room && !visibility.telemetry);
    }

    #[test]
    fn default_visibility_has_three_work_areas() {
        let visibility = WindowVisibility::default();
        assert!(visibility.library);
        assert!(visibility.hangar);
        assert!(visibility.modmenu);
        assert!(!visibility.engine_room);
        assert!(!visibility.telemetry);
    }

    #[test]
    fn ad_hoc_options_adds_benchmark_hud() {
        let (_tmp, mut state) = state_with_games(&[]);

        state.benchmark_hud = false;
        assert!(state.ad_hoc_options().extra_env.is_empty());

        state.benchmark_hud = true;
        let options = state.ad_hoc_options();
        assert_eq!(
            options.extra_env.get("DXVK_HUD").map(String::as_str),
            Some("fps,gpuload,devinfo")
        );

        // Launch-editor env never leaks into a Quick Test run.
        state
            .launch_options
            .extra_env
            .insert("OTHER".to_string(), "1".to_string());
        let options = state.ad_hoc_options();
        assert!(!options.extra_env.contains_key("OTHER"));
        assert!(options.extra_env.contains_key("DXVK_HUD"));
    }

    #[test]
    fn run_ad_hoc_exe_requires_a_path() {
        let (_tmp, mut state) = state_with_games(&[]);
        state.ad_hoc_exe = "   ".to_string();
        state.run_ad_hoc_exe();
        assert_eq!(state.ad_hoc_status, "enter an .exe path");
        assert!(!state.task_busy());
    }

    #[test]
    fn select_game_loads_its_tweaks() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        save_game(&paths.games_dir(), &GameConfig::sample("alpha")).unwrap();
        let mut beta = GameConfig::sample("beta");
        beta.tweaks = Tweaks::preset(PerfPreset::Battery);
        save_game(&paths.games_dir(), &beta).unwrap();
        let mut state = GuiState::new(paths).unwrap();

        let index = state
            .games
            .iter()
            .position(|game| game.id == "beta")
            .unwrap();
        state.select_game(index);
        assert_eq!(state.selected, index);
        assert_eq!(state.tweaks.perf_preset, PerfPreset::Battery);
        assert_eq!(state.selected_tweaks().perf_preset, PerfPreset::Battery);
        state.selected_tweaks_mut().box64.bigblock = 1;
        assert_eq!(state.tweaks.box64.bigblock, 1);
    }

    #[test]
    fn save_tweaks_persists_round_trip() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        let id = state.games[state.selected].id.clone();
        state.tweaks.graphics.dxvk_hud = vec!["fps".to_string()];
        state.tweaks.box64.bigblock = 3;
        state.tweaks_dirty = true;

        state.save_tweaks();
        assert!(!state.tweaks_dirty);
        assert!(state.status.contains("tweaks saved"));

        let (games, _) = load_games_report(&state.paths.games_dir());
        let game = games.iter().find(|game| game.id == id).unwrap();
        assert_eq!(game.tweaks.box64.bigblock, 3);
        assert_eq!(game.tweaks.graphics.dxvk_hud, vec!["fps".to_string()]);

        let text =
            std::fs::read_to_string(state.paths.games_dir().join(format!("{id}.toml"))).unwrap();
        assert!(text.contains("[tweaks"));
    }

    #[test]
    fn apply_perf_preset_changes_box64_and_persists() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        let id = state.games[state.selected].id.clone();
        state.apply_perf_preset(PerfPreset::Overdrive);
        assert_eq!(state.tweaks.box64.bigblock, 3);
        assert!(state.status.contains("Overdrive"));

        let (games, _) = load_games_report(&state.paths.games_dir());
        let game = games.iter().find(|game| game.id == id).unwrap();
        assert_eq!(game.tweaks.box64.bigblock, 3);
        assert_eq!(game.tweaks.perf_preset, PerfPreset::Overdrive);
    }

    #[test]
    fn add_and_remove_dll_override() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        let id = state.games[state.selected].id.clone();

        state.add_dll_override("d3d11", "n,b");
        assert!(state
            .tweaks
            .dll_overrides
            .iter()
            .any(|entry| entry.dll == "d3d11" && entry.mode == "n,b"));

        // Re-adding the same DLL replaces its mode instead of duplicating it.
        state.add_dll_override("d3d11", "d");
        assert_eq!(
            state
                .tweaks
                .dll_overrides
                .iter()
                .filter(|entry| entry.dll == "d3d11")
                .count(),
            1
        );
        assert_eq!(state.tweaks.dll_overrides[0].mode, "d");

        // Invalid names are rejected without touching the list.
        state.add_dll_override("bad name", "n");
        assert_eq!(state.tweaks.dll_overrides.len(), 1);

        let (games, _) = load_games_report(&state.paths.games_dir());
        let game = games.iter().find(|game| game.id == id).unwrap();
        assert_eq!(game.tweaks.dll_overrides.len(), 1);

        state.remove_dll_override(0);
        assert!(state.tweaks.dll_overrides.is_empty());

        // Out-of-range removals are ignored.
        state.remove_dll_override(9);
        assert!(state.tweaks.dll_overrides.is_empty());
    }

    #[test]
    fn add_and_remove_env_var() {
        let (_tmp, mut state) = state_with_games(&["demo"]);
        let id = state.games[state.selected].id.clone();

        state.add_env_var("BOX64_DYNAREC_BIGBLOCK", "1");
        let (games, _) = load_games_report(&state.paths.games_dir());
        let game = games.iter().find(|game| game.id == id).unwrap();
        assert_eq!(game.env.get("BOX64_DYNAREC_BIGBLOCK").unwrap(), "1");

        // Invalid keys are rejected.
        state.add_env_var("bad key", "x");
        let (games, _) = load_games_report(&state.paths.games_dir());
        let game = games.iter().find(|game| game.id == id).unwrap();
        assert!(!game.env.contains_key("bad key"));

        state.remove_env_var("BOX64_DYNAREC_BIGBLOCK");
        let (games, _) = load_games_report(&state.paths.games_dir());
        let game = games.iter().find(|game| game.id == id).unwrap();
        assert!(!game.env.contains_key("BOX64_DYNAREC_BIGBLOCK"));
    }

    #[test]
    fn filtered_log_applies_levels_newest_first() {
        let (_tmp, mut state) = state_with_games(&[]);
        state.log = vec![
            "all good".to_string(),
            "WARN slow".to_string(),
            "ERROR boom".to_string(),
            "panic now".to_string(),
        ];

        state.log_filter = LogFilter::All;
        assert_eq!(
            state.filtered_log(),
            vec!["panic now", "ERROR boom", "WARN slow", "all good"]
        );

        state.log_filter = LogFilter::Error;
        assert_eq!(state.filtered_log(), vec!["panic now", "ERROR boom"]);

        state.log_filter = LogFilter::Warn;
        assert_eq!(
            state.filtered_log(),
            vec!["panic now", "ERROR boom", "WARN slow"]
        );

        state.log_filter = LogFilter::Info;
        assert_eq!(state.filtered_log(), vec!["all good"]);

        assert_eq!(LogFilter::ALL.len(), 4);
        assert_eq!(LogFilter::Error.label(), "Error");
    }

    #[test]
    fn filtered_log_is_capped_at_500() {
        let (_tmp, mut state) = state_with_games(&[]);
        state.log = (0..600).map(|i| format!("info {i}")).collect();
        state.log_filter = LogFilter::Info;
        let filtered = state.filtered_log();
        assert_eq!(filtered.len(), 500);
        assert_eq!(filtered.first().copied(), Some("info 599"));
    }

    #[test]
    fn filtered_games_matches_search() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let mut alpha = GameConfig::sample("alpha");
        alpha.title = "Alpha Adventure".to_string();
        alpha.description = Some("a cozy puzzle game".to_string());
        save_game(&paths.games_dir(), &alpha).unwrap();
        let mut beta = GameConfig::sample("beta");
        beta.title = "Beta Blaster".to_string();
        save_game(&paths.games_dir(), &beta).unwrap();
        let mut state = GuiState::new(paths).unwrap();

        let all = state.filtered_games();
        assert_eq!(all.len(), 2);

        state.search = "ALP".to_string();
        let found = state.filtered_games();
        assert_eq!(found.len(), 1);
        assert_eq!(state.games[found[0]].id, "alpha");

        state.search = "puzzle".to_string();
        let found = state.filtered_games();
        assert_eq!(found.len(), 1);
        assert_eq!(state.games[found[0]].id, "alpha");

        state.search = "zzz".to_string();
        assert!(state.filtered_games().is_empty());
    }

    #[test]
    fn clone_container_drive_map_and_windows_version() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "src", WineArch::Win64).unwrap();
        let mut state = GuiState::new(paths).unwrap();

        state.selected_container = state
            .containers
            .iter()
            .position(|container| container.name == "src")
            .unwrap();
        state.clone_selected_container("dst");
        let clone = state
            .containers
            .iter()
            .find(|container| container.name == "dst")
            .expect("container cloned");
        assert!(clone.path.is_dir());
        assert!(state.status.contains("cloned"));

        let target = tmp.path().join("games");
        std::fs::create_dir_all(&target).unwrap();
        state.add_drive_map("dst", "e", &target.display().to_string());
        let clone = state
            .containers
            .iter()
            .find(|container| container.name == "dst")
            .unwrap();
        assert!(clone
            .drive_maps
            .iter()
            .any(|map| map.letter == "e" && map.target == target.display().to_string()));
        assert!(clone.path.join("dosdevices/e:").symlink_metadata().is_ok());

        state.set_container_windows_version("dst", "Windows 11");
        let clone = state
            .containers
            .iter()
            .find(|container| container.name == "dst")
            .unwrap();
        assert_eq!(clone.windows_version.as_deref(), Some("Windows 11"));

        state.set_container_services("dst", true);
        let clone = state
            .containers
            .iter()
            .find(|container| container.name == "dst")
            .unwrap();
        assert_eq!(clone.services_mode.as_deref(), Some("essential"));

        state.remove_drive_map("dst", "e");
        let clone = state
            .containers
            .iter()
            .find(|container| container.name == "dst")
            .unwrap();
        assert!(!clone.drive_maps.iter().any(|map| map.letter == "e"));
    }

    #[test]
    fn telemetry_refresh_does_not_panic() {
        let (_tmp, mut state) = state_with_games(&[]);
        let before = state.telemetry.timestamp_unix;
        state.refresh_telemetry();
        assert!(state.telemetry.memory_used_percent() <= 100);
        assert!(state.telemetry.timestamp_unix > 0);
        assert!(state.telemetry.timestamp_unix >= before);
        assert!(state.last_telemetry.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn filtered_containers_matches_name_arch_and_driver() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "alpha", WineArch::Win64).unwrap();
        create_container(&paths, "beta", WineArch::Win32).unwrap();
        set_container_defaults(
            &paths,
            "alpha",
            &ContainerDefaults {
                driver: Some("turnip".to_string()),
                ..ContainerDefaults::default()
            },
        )
        .unwrap();
        let mut state = GuiState::new(paths).unwrap();

        // Empty search keeps every container and its original index.
        let all = state.filtered_containers();
        assert_eq!(all.len(), state.containers.len());

        state.container_search = "ALP".to_string();
        let found = state.filtered_containers();
        assert_eq!(found.len(), 1);
        assert_eq!(state.containers[found[0]].name, "alpha");

        state.container_search = "win32".to_string();
        let found = state.filtered_containers();
        assert_eq!(found.len(), 1);
        assert_eq!(state.containers[found[0]].name, "beta");

        state.container_search = "turnip".to_string();
        let found = state.filtered_containers();
        assert_eq!(found.len(), 1);
        assert_eq!(state.containers[found[0]].name, "alpha");

        state.container_search = "zzz".to_string();
        assert!(state.filtered_containers().is_empty());
    }

    #[test]
    fn save_container_defaults_round_trips_all_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        let mut state = GuiState::new(paths).unwrap();
        let index = state
            .containers
            .iter()
            .position(|container| container.name == "direct")
            .unwrap();
        state.select_container(index);

        state.save_container_defaults(
            Some("turnip".to_string()),
            Some("2.5.3".to_string()),
            Some("1600x720".to_string()),
            Some(PerfPreset::Battery),
            Some("proton".to_string()),
            Some(X11Backend::TermuxX11Extra),
        );
        let defaults = state.selected_container_defaults().unwrap();
        assert_eq!(defaults.driver.as_deref(), Some("turnip"));
        assert_eq!(defaults.dxvk.as_deref(), Some("2.5.3"));
        assert_eq!(defaults.resolution.as_deref(), Some("1600x720"));
        assert_eq!(defaults.perf_preset, Some(PerfPreset::Battery));
        assert_eq!(defaults.x11_backend, Some(X11Backend::TermuxX11Extra));
        assert_eq!(
            state
                .selected_container_info()
                .unwrap()
                .default_runner
                .as_deref(),
            Some("proton")
        );
        assert_eq!(state.launch_options.runner.as_deref(), Some("proton"));
        assert_eq!(
            state.launch_options.x11_backend,
            Some(X11Backend::TermuxX11Extra)
        );

        // Empty strings and the system runner are normalised to unset.
        state.save_container_defaults(
            Some("  ".to_string()),
            Some(String::new()),
            Some(String::new()),
            None,
            Some("system".to_string()),
            None,
        );
        assert_eq!(
            state.selected_container_defaults().unwrap(),
            ContainerDefaults::default()
        );
        assert!(state
            .selected_container_info()
            .unwrap()
            .default_runner
            .is_none());
        assert!(state.launch_options.runner.is_none());
        assert!(state.launch_options.x11_backend.is_none());
    }

    #[test]
    fn save_container_defaults_preserves_tweaks_and_env() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "tuned", WineArch::Win64).unwrap();
        let tweaks = Tweaks::preset(PerfPreset::Battery);
        set_container_tweaks(&paths, "tuned", Some(&tweaks)).unwrap();
        let mut env = BTreeMap::new();
        env.insert("DXVK_HUD".to_string(), "fps".to_string());
        env.insert("MANGOHUD".to_string(), "1".to_string());
        set_container_env(&paths, "tuned", &env).unwrap();
        let mut state = GuiState::new(paths).unwrap();
        let index = state
            .containers
            .iter()
            .position(|container| container.name == "tuned")
            .unwrap();
        state.select_container(index);

        state.save_container_defaults(
            Some("turnip".to_string()),
            None,
            None,
            Some(PerfPreset::Overdrive),
            None,
            None,
        );

        let info = load_container(&state.paths, "tuned").unwrap();
        assert_eq!(info.default_tweaks.as_ref(), Some(&tweaks));
        assert_eq!(info.default_env, env);
        assert_eq!(info.default_perf_preset, Some(PerfPreset::Overdrive));
        assert_eq!(info.default_driver.as_deref(), Some("turnip"));
    }

    #[test]
    fn sync_launch_options_reads_the_container_x11_backend() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "client", WineArch::Win64).unwrap();
        set_container_defaults(
            &paths,
            "client",
            &ContainerDefaults {
                x11_backend: Some(X11Backend::TermuxX11Extra),
                ..ContainerDefaults::default()
            },
        )
        .unwrap();
        let mut state = GuiState::new(paths).unwrap();
        let index = state
            .containers
            .iter()
            .position(|container| container.name == "client")
            .unwrap();

        state.select_container(index);
        assert_eq!(
            state.launch_options.x11_backend,
            Some(X11Backend::TermuxX11Extra)
        );
    }

    #[test]
    fn launch_options_track_container_selection_and_keep_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "alpha", WineArch::Win64).unwrap();
        create_container(&paths, "beta", WineArch::Win64).unwrap();
        set_container_defaults(
            &paths,
            "alpha",
            &ContainerDefaults {
                driver: Some("turnip".to_string()),
                dxvk: Some("2.5.3".to_string()),
                resolution: Some("1600x720".to_string()),
                perf_preset: Some(PerfPreset::Battery),
                x11_backend: Some(X11Backend::TermuxX11),
                ..ContainerDefaults::default()
            },
        )
        .unwrap();
        set_container_runner(&paths, "alpha", Some("proton")).unwrap();
        let mut state = GuiState::new(paths).unwrap();

        let alpha = state
            .containers
            .iter()
            .position(|container| container.name == "alpha")
            .unwrap();
        let beta = state
            .containers
            .iter()
            .position(|container| container.name == "beta")
            .unwrap();

        state.select_container(alpha);
        assert_eq!(state.launch_options.runner.as_deref(), Some("proton"));
        assert_eq!(state.launch_options.driver.as_deref(), Some("turnip"));
        assert_eq!(state.launch_options.dxvk.as_deref(), Some("2.5.3"));
        assert_eq!(state.launch_options.resolution.as_deref(), Some("1600x720"));
        assert_eq!(
            state.launch_options.x11_backend,
            Some(X11Backend::TermuxX11)
        );

        // Unsaved edits survive a refresh of the same selection.
        state.launch_options.driver = Some("system".to_string());
        state.refresh();
        assert_eq!(state.launch_options.driver.as_deref(), Some("system"));

        // Selecting another container reloads that container's defaults.
        state.select_container(beta);
        assert!(state.launch_options.runner.is_none());
        assert!(state.launch_options.driver.is_none());
        assert!(state.launch_options.dxvk.is_none());
        assert!(state.launch_options.resolution.is_none());
        assert!(state.launch_options.x11_backend.is_none());

        state.select_container(alpha);
        assert_eq!(state.launch_options.driver.as_deref(), Some("turnip"));
        assert_eq!(
            state.launch_options.x11_backend,
            Some(X11Backend::TermuxX11)
        );
    }

    #[test]
    fn selecting_a_container_reloads_defaults_from_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "alpha", WineArch::Win64).unwrap();
        create_container(&paths, "beta", WineArch::Win64).unwrap();
        set_container_defaults(
            &paths,
            "alpha",
            &ContainerDefaults {
                driver: Some("purple-turnip".to_string()),
                dxvk: Some("2.5.3".to_string()),
                ..ContainerDefaults::default()
            },
        )
        .unwrap();
        set_container_runner(&paths, "alpha", Some("hangover-termux")).unwrap();
        let mut state = GuiState::new(paths).unwrap();
        let alpha = state
            .containers
            .iter()
            .position(|container| container.name == "alpha")
            .unwrap();
        let beta = state
            .containers
            .iter()
            .position(|container| container.name == "beta")
            .unwrap();

        state.select_container(alpha);
        assert_eq!(
            state.launch_options.runner.as_deref(),
            Some("hangover-termux")
        );
        assert_eq!(
            state.launch_options.driver.as_deref(),
            Some("purple-turnip")
        );
        assert_eq!(state.launch_options.dxvk.as_deref(), Some("2.5.3"));

        // Rewrite alpha's defaults directly on disk, bypassing the GUI.
        set_container_defaults(
            &state.paths,
            "alpha",
            &ContainerDefaults {
                driver: Some("new-driver".to_string()),
                dxvk: Some("9.9.9".to_string()),
                resolution: Some("1920x1080".to_string()),
                ..ContainerDefaults::default()
            },
        )
        .unwrap();
        set_container_runner(&state.paths, "alpha", Some("box64-termux")).unwrap();

        state.select_container(beta);
        assert!(state.launch_options.runner.is_none());
        assert!(state.launch_options.driver.is_none());
        assert!(state.launch_options.dxvk.is_none());

        state.select_container(alpha);
        assert_eq!(state.launch_options.runner.as_deref(), Some("box64-termux"));
        assert_eq!(state.launch_options.driver.as_deref(), Some("new-driver"));
        assert_eq!(state.launch_options.dxvk.as_deref(), Some("9.9.9"));
        assert_eq!(
            state.launch_options.resolution.as_deref(),
            Some("1920x1080")
        );

        // Beta still displays the system defaults.
        state.select_container(beta);
        assert!(state.launch_options.runner.is_none());
        assert!(state.launch_options.driver.is_none());
    }

    #[test]
    fn hub_sources_always_include_builtins() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        // A custom catalogue must not hide the shipped sources.
        tdeck_core::hub::save_hub(
            &paths,
            &tdeck_core::hub::HubConfig {
                sources: vec![HubSource {
                    name: "custom-source".to_string(),
                    kind: HubKind::Driver,
                    repo: Some("owner/repo".to_string()),
                    url: None,
                    asset: None,
                    description: None,
                }],
            },
        )
        .unwrap();

        let state = GuiState::new(paths).unwrap();
        for name in [
            "purple-turnip",
            "termux-desktop-turnip",
            "hangover-termux",
            "box64-termux",
            "dxvk",
            "dxvk-sarek",
        ] {
            assert!(
                state
                    .hub_sources
                    .iter()
                    .any(|source| source.name.eq_ignore_ascii_case(name)),
                "missing hub source {name}"
            );
        }
        for removed in ["proton-wine", "wine-builds", "box64"] {
            assert!(
                !state
                    .hub_sources
                    .iter()
                    .any(|source| source.name.eq_ignore_ascii_case(removed)),
                "hub source {removed} should be gone"
            );
        }
        assert!(state
            .hub_sources
            .iter()
            .any(|source| source.name == "custom-source"));
    }

    #[test]
    fn hub_sources_ship_each_builtin_repo_once() {
        let (_tmp, state) = state_with_games(&[]);
        for name in [
            "hangover-termux",
            "box64-termux",
            "purple-turnip",
            "termux-desktop-turnip",
            "DXVK",
            "dxvk-sarek",
        ] {
            let count = state
                .hub_sources
                .iter()
                .filter(|source| source.name.eq_ignore_ascii_case(name))
                .count();
            assert_eq!(count, 1, "expected exactly one hub source {name}");
        }
    }

    #[test]
    fn container_statuses_track_containers_and_fresh_is_not_running() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "fresh", WineArch::Win64).unwrap();
        let mut state = GuiState::new(paths).unwrap();

        assert_eq!(state.container_statuses.len(), state.containers.len());
        let index = state
            .containers
            .iter()
            .position(|container| container.name == "fresh")
            .unwrap();
        assert!(!state.container_status(index).running);
        assert_eq!(state.container_status(index), ContainerStatus::default());

        state.refresh();
        assert_eq!(state.container_statuses.len(), state.containers.len());
        // Out-of-range lookups return the default rather than panicking.
        assert_eq!(state.container_status(9999), ContainerStatus::default());
    }

    #[test]
    fn kill_selected_container_does_not_panic() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        let mut state = GuiState::new(paths).unwrap();
        let index = state
            .containers
            .iter()
            .position(|container| container.name == "direct")
            .unwrap();
        state.select_container(index);

        state.kill_selected_container();
        assert!(!state.kill_status.is_empty());
        assert_eq!(state.container_statuses.len(), state.containers.len());

        // A deck without a resolvable wineserver must still report a summary.
        state.kill_all_wine();
        assert!(!state.kill_status.is_empty());
        assert!(!state.kill_status.contains("os error 2"));
        assert_eq!(state.container_statuses.len(), state.containers.len());
        for status in &state.container_statuses {
            assert!(!status.running || status.processes > 0);
        }
    }

    #[test]
    fn kill_all_wine_on_empty_deck_reports_success() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        let mut state = GuiState::new(paths).unwrap();

        state.kill_all_wine();

        assert!(!state.kill_status.is_empty());
        assert!(!state.kill_status.contains("os error 2"));
        assert!(!state.status.contains("os error 2"));
        assert_eq!(state.container_statuses.len(), state.containers.len());
    }

    #[test]
    fn launching_a_container_without_wine_does_not_panic() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        create_container(&paths, "direct", WineArch::Win64).unwrap();
        let mut state = GuiState::new(paths).unwrap();
        let index = state
            .containers
            .iter()
            .position(|container| container.name == "direct")
            .unwrap();
        state.select_container(index);
        // Force a deterministic runner failure so a real Wine install on this
        // device is never launched.
        state.launch_options.runner = Some("missing-test-runner".to_string());
        // Keep an X11 session so the plan path is valid and the runner error is
        // what surfaces instead of a display error.
        state.session.mode = tdeck_core::SessionMode::X11;
        state.session.display = Some(":0".to_string());

        state.launch_selected_container_desktop();
        assert!(state.task_busy());
        assert!(state.task_label.starts_with("container:"));

        let deadline = Instant::now() + Duration::from_secs(10);
        while state.task_busy() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            state.poll_launch();
        }
        assert!(!state.task_busy(), "container launch worker did not finish");
        assert!(state.task_label.is_empty());
        assert!(
            state.status.contains("missing-test-runner")
                || state
                    .log
                    .iter()
                    .any(|line| line.contains("missing-test-runner")),
            "status and log should mention the missing runner: status={:?} log={:?}",
            state.status,
            state.log
        );
    }

    #[test]
    fn runner_choices_show_label_but_keep_raw_name() {
        let (_tmp, mut state) = state_with_games(&[]);
        add_runner(&state, "wine-builds-11.23", 0x3E, true);
        state.refresh();

        let choices = state.runner_choices();
        let (label, value) = choices
            .iter()
            .find(|(_, value)| value == "wine-builds-11.23")
            .expect("installed runner is listed");
        assert_eq!(value, "wine-builds-11.23");
        assert_eq!(label, "wine-builds-11.23 [x86_64 -> box64]");

        // Selecting by raw name keeps that raw name in the launch options.
        state.launch_options.runner = Some(value.clone());
        let index = choices
            .iter()
            .position(|(_, candidate)| candidate == value)
            .unwrap();
        assert_eq!(choices[index].1, "wine-builds-11.23");
        assert_eq!(
            state.launch_options.runner.as_deref(),
            Some("wine-builds-11.23")
        );
        assert!(choices[index].0.contains("x86_64 -> box64"));
    }

    #[test]
    fn driver_choices_keep_full_versioned_names() {
        let (_tmp, state) = state_with_games(&[]);
        add_driver(&state, "purple-turnip-v26.1.0");
        let mut state = state;
        state.refresh();
        let names = state.driver_choices();
        assert!(names.iter().any(|name| name == "system"));
        assert!(names.iter().any(|name| name == "purple-turnip-v26.1.0"));
    }

    #[test]
    fn hub_version_selection_drives_the_install_request() {
        let (_tmp, mut state) = state_with_games(&[]);
        state.select_hub_source("hangover-termux");
        state.hub_versions = vec![
            release("11.23", &["hangover-termux.tar.xz"]),
            release("11.22", &["hangover-termux-11.22.tar.xz"]),
        ];

        state.select_hub_version(1);
        assert_eq!(state.selected_hub_tag(), Some("11.22"));
        let (source, tag) = state.selected_hub_install_request().unwrap();
        assert_eq!(source.name, "hangover-termux");
        assert_eq!(tag, "11.22");

        // Out-of-range indices clamp to the last release.
        state.select_hub_version(99);
        assert_eq!(state.selected_hub_tag(), Some("11.22"));
    }

    #[test]
    fn release_label_reports_assets_or_a_source_build() {
        let with_asset = release("11.23", &["wine-builds-11.23.tar.zst"]);
        assert_eq!(
            release_label(&with_asset),
            "11.23 | wine-builds-11.23.tar.zst"
        );
        let box64 = release("v0.3.6", &[]);
        assert_eq!(release_label(&box64), "v0.3.6 (source build)");
    }

    #[test]
    fn hub_modal_keeps_unsaved_launch_options() {
        let (_tmp, mut state) = state_with_games(&[]);
        state.launch_options.runner = Some("wine-builds-11.23".to_string());
        state.launch_options.driver = Some("purple-turnip-v26.1.0".to_string());
        state.launch_options.dxvk = Some("2.5.3".to_string());
        state.launch_options.resolution = Some("1600x720".to_string());
        state.launch_options.x11_backend = Some(X11Backend::TermuxX11);

        state.open_modal(FormKind::Hub);
        state.close_modal();

        assert_eq!(
            state.launch_options.runner.as_deref(),
            Some("wine-builds-11.23")
        );
        assert_eq!(
            state.launch_options.driver.as_deref(),
            Some("purple-turnip-v26.1.0")
        );
        assert_eq!(state.launch_options.dxvk.as_deref(), Some("2.5.3"));
        assert_eq!(state.launch_options.resolution.as_deref(), Some("1600x720"));
        assert_eq!(
            state.launch_options.x11_backend,
            Some(X11Backend::TermuxX11)
        );
    }
}
