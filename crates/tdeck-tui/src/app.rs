//! Mutable state of the terminal launcher.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent};
use tdeck_core::config::{delete_game, load_games_report, save_game, save_game_profile};
use tdeck_core::container_runner::{
    container_status as query_container_status, kill_container, launch_container_desktop,
    launch_container_tool, ContainerStatus, ContainerTool,
};
use tdeck_core::containers::{
    create_container_with, delete_container, load_container, scan_containers,
    set_container_defaults, set_container_driver, set_container_dxvk, set_container_env,
    set_container_runner, set_container_tweaks, ContainerDefaults,
};
use tdeck_core::discover::{auto_discover, import_path};
use tdeck_core::drivers::scan_drivers;
use tdeck_core::dxvk::scan_dxvk;
use tdeck_core::hub::{
    available_sources, builtin_sources, DownloadProgress, HubClient, HubKind, HubSource,
    ReleaseVersion,
};
use tdeck_core::launch::launch_game;
use tdeck_core::models::validate_resolution;
use tdeck_core::runners::scan_all_runner_info;
use tdeck_core::session::{detect, SessionInfo};
use tdeck_core::tweaks::{
    DllOverride, PerfPreset, Tweaks, AUDIO_BACKENDS, DXVK_HUD_ITEMS, ENGINE_PRESETS,
    GLSL_VERSION_OVERRIDES, GL_VERSION_OVERRIDES, MOUSE_WARP_MODES, OFFSCREEN_MODES,
    PRESENT_MODES, RESOLUTIONS, TU_DEBUG_FLAGS, VKD3D_OPTIONS,
};
use tdeck_core::{
    run_ad_hoc_exe, test_driver_icd, DeckPaths, DriverProfile, DriverTestReport, DxvkProfile,
    GameConfig, Result, RunnerKind, WineArch,
};

/// How long a completed (`Done`) progress bar stays visible before it clears.
const PROGRESS_DONE_LINGER: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Library,
    Containers,
    Drivers,
    Hub,
    Logs,
}

impl Tab {
    pub fn title(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::Containers => "Containers",
            Self::Drivers => "Drivers",
            Self::Hub => "Remote Hub",
            Self::Logs => "Logs",
        }
    }

    /// One-based tab number shown in the tab bar and bound to `1`-`5`.
    pub fn number(self) -> usize {
        match self {
            Self::Library => 1,
            Self::Containers => 2,
            Self::Drivers => 3,
            Self::Hub => 4,
            Self::Logs => 5,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Library => Self::Containers,
            Self::Containers => Self::Drivers,
            Self::Drivers => Self::Hub,
            Self::Hub => Self::Logs,
            Self::Logs => Self::Library,
        }
    }

    fn previous(self) -> Self {
        match self {
            Self::Library => Self::Logs,
            Self::Containers => Self::Library,
            Self::Drivers => Self::Containers,
            Self::Hub => Self::Drivers,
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
    AdHocExe,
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

/// Which profile an open [`TweaksEditor`] writes back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TweaksTarget {
    /// Index into the current library list.
    Game(usize),
    /// Container name, resolved by the core on save.
    Container(String),
}

/// Input style for one tweak row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TweakFieldKind {
    /// One of a fixed list, cycled with Left/Right.
    Choice,
    /// Free text, edited with the keyboard.
    Text,
}

/// One editable row in the tweaks editor.
#[derive(Debug, Clone)]
pub struct TweakField {
    pub label: String,
    pub value: String,
    pub choices: Vec<String>,
    pub hint: String,
    pub kind: TweakFieldKind,
}

/// Scrollable editor for every Mod Menu / Engine Room knob.
#[derive(Debug, Clone)]
pub struct TweaksEditor {
    pub title: String,
    pub target: TweaksTarget,
    pub fields: Vec<TweakField>,
    pub active: usize,
    pub scroll: usize,
    pub hint: String,
    pub error: Option<String>,
    /// Base tweaks used when a preset is applied.
    tweaks: Tweaks,
    /// Custom `[env]` entries, preserved across preset refreshes.
    env: BTreeMap<String, String>,
    /// Resolution choice, preserved across preset refreshes.
    resolution: String,
}

const TWEAK_PAGE: usize = 10;
const TWEAK_VISIBLE_ROWS: usize = 14;

impl TweaksEditor {
    fn new(
        title: String,
        target: TweaksTarget,
        tweaks: Tweaks,
        env: BTreeMap<String, String>,
        resolution: String,
    ) -> Self {
        let fields = tweak_fields(&tweaks, &env, &resolution);
        Self {
            title,
            target,
            fields,
            active: 0,
            scroll: 0,
            hint: "Up/Down/Tab field · ←/→ choose · type to edit · PgUp/PgDn scroll · Enter save · Esc cancel"
                .to_string(),
            error: None,
            tweaks,
            env,
            resolution,
        }
    }

    fn field(&self, label: &str) -> Option<&TweakField> {
        self.fields.iter().find(|field| field.label == label)
    }

    fn get(&self, label: &str) -> Option<&str> {
        self.field(label).map(|field| field.value.as_str())
    }

    fn field_index(&self, label: &str) -> Option<usize> {
        self.fields.iter().position(|field| field.label == label)
    }

    fn active_label(&self) -> Option<&str> {
        self.fields.get(self.active).map(|field| field.label.as_str())
    }

    fn active_is_text(&self) -> bool {
        self.fields
            .get(self.active)
            .is_some_and(|field| field.kind == TweakFieldKind::Text)
    }

    fn move_active(&mut self, delta: isize) {
        if self.fields.is_empty() {
            return;
        }
        let len = self.fields.len() as isize;
        let mut next = self.active as isize + delta;
        if next < 0 {
            next = len - 1;
        } else if next >= len {
            next = 0;
        }
        self.active = next as usize;
        self.ensure_visible();
    }

    fn page(&mut self, delta: isize) {
        if self.fields.is_empty() {
            return;
        }
        let last = self.fields.len() as isize - 1;
        let next = (self.active as isize + delta).clamp(0, last);
        self.active = next as usize;
        self.ensure_visible();
    }

    fn ensure_visible(&mut self) {
        if self.active < self.scroll {
            self.scroll = self.active;
        } else if self.active >= self.scroll + TWEAK_VISIBLE_ROWS {
            self.scroll = self.active + 1 - TWEAK_VISIBLE_ROWS;
        }
    }

    /// Cycle a choice row. Returns false for text rows.
    fn cycle_active(&mut self, forward: bool) -> bool {
        let Some(field) = self.fields.get_mut(self.active) else {
            return false;
        };
        if field.kind != TweakFieldKind::Choice || field.choices.is_empty() {
            return false;
        }
        let count = field.choices.len();
        let index = field.choices.iter().position(|choice| choice == &field.value);
        let next = match index {
            Some(index) if forward => (index + 1) % count,
            Some(index) => (index + count - 1) % count,
            None => 0,
        };
        field.value = field.choices[next].clone();
        true
    }

    fn push_char(&mut self, c: char) {
        if !self.active_is_text() {
            return;
        }
        if let Some(field) = self.fields.get_mut(self.active) {
            field.value.push(c);
        }
        self.error = None;
    }

    fn backspace(&mut self) {
        if !self.active_is_text() {
            return;
        }
        if let Some(field) = self.fields.get_mut(self.active) {
            field.value.pop();
        }
        self.error = None;
    }

    /// Record that a knob now differs from the selected preset.
    fn mark_custom(&mut self) {
        self.tweaks.perf_preset = PerfPreset::Custom;
        if let Some(index) = self.field_index("Preset") {
            self.fields[index].value = PerfPreset::Custom.label().to_string();
        }
    }

    /// Apply the preset currently shown in the Preset row and refresh knobs.
    fn apply_selected_preset(&mut self) {
        // Fold current rows into the base first, so applying the preset only
        // rewrites the knobs that preset actually controls.
        if let Ok((tweaks, env, resolution)) = parse_tweaks_editor(self) {
            self.tweaks = tweaks;
            self.env = env;
            self.resolution = resolution;
        }
        let label = self.get("Preset").unwrap_or_default().to_string();
        let Some(preset) = ENGINE_PRESETS
            .iter()
            .copied()
            .find(|preset| preset.label() == label)
        else {
            return;
        };
        self.tweaks.apply_preset(preset);
        self.tweaks.perf_preset = preset;
        self.rebuild_knobs();
    }

    /// Regenerate preset-driven rows while keeping raw text edits intact.
    fn rebuild_knobs(&mut self) {
        let previous = std::mem::take(&mut self.fields);
        let mut fields = tweak_fields(&self.tweaks, &self.env, &self.resolution);
        for field in &mut fields {
            if field.kind == TweakFieldKind::Text && field.label != "Frame limit" {
                if let Some(old) = previous.iter().find(|old| old.label == field.label) {
                    field.value = old.value.clone();
                }
            }
        }
        self.fields = fields;
        if self.active >= self.fields.len() {
            self.active = 0;
        }
        self.ensure_visible();
    }

    /// DLL overrides and extra env do not change the perf preset.
    fn preset_sensitive(label: &str) -> bool {
        !matches!(
            label,
            "Preset" | "Resolution" | "DLL overrides" | "Env variables"
        )
    }
}

/// Messages from a background maintenance task.
#[derive(Debug)]
enum TaskEvent {
    Log(String),
    Progress(DownloadProgress),
    DriverTest(DriverTestReport),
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
    /// Highlight in the Drivers tab.
    pub selected_driver: usize,
    /// Last Vulkan ICD test result, if one has run this session.
    pub driver_test: Option<DriverTestReport>,
    /// Driver name the last [`DriverTestReport`] belongs to.
    pub driver_test_driver: String,
    pub container_statuses: Vec<ContainerStatus>,
    /// Container name awaiting a one-key delete confirmation.
    pub pending_delete: Option<String>,
    /// Status shown before a delete confirmation prompt, restored on cancel.
    pending_delete_status: Option<String>,
    /// Game id awaiting a one-key delete confirmation.
    pub pending_game_delete: Option<String>,
    /// Status shown before a game delete confirmation prompt, restored on cancel.
    pending_game_delete_status: Option<String>,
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
    pub tweaks_editor: Option<TweaksEditor>,
    task_lock: tdeck_core::TaskLock,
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
        let runners = scan_all_runner_info(&paths);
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
            selected_driver: 0,
            driver_test: None,
            driver_test_driver: String::new(),
            container_statuses,
            pending_delete: None,
            pending_delete_status: None,
            pending_game_delete: None,
            pending_game_delete_status: None,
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
            tweaks_editor: None,
            task_lock: tdeck_core::TaskLock::new(),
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

    /// Whether a background maintenance task currently holds the task lock.
    pub fn task_busy(&self) -> bool {
        self.task_lock.is_busy()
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

    /// Move the driver highlight down, clamped to the last entry.
    pub fn select_driver_next(&mut self) {
        if !self.drivers.is_empty() {
            self.selected_driver = (self.selected_driver + 1).min(self.drivers.len() - 1);
        }
    }

    /// Move the driver highlight up, clamped at zero.
    pub fn select_driver_previous(&mut self) {
        self.selected_driver = self.selected_driver.saturating_sub(1);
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
            Tab::Drivers => self.select_driver_next(),
            Tab::Hub => self.select_hub_next(),
            Tab::Logs => {}
        }
    }

    /// Move the highlight for the active tab. Logs has no list.
    pub fn select_active_previous(&mut self) {
        match self.tab {
            Tab::Library => self.select_previous(),
            Tab::Containers => self.select_container_previous(),
            Tab::Drivers => self.select_driver_previous(),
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

    /// Enter for the active tab: launch a game, open a container desktop, test
    /// the selected Vulkan ICD, or open the release picker for the highlighted
    /// hub source.
    pub fn enter_active_tab(&mut self) {
        match self.tab {
            Tab::Library => self.request_launch(),
            Tab::Containers => self.launch_selected_container_desktop(),
            Tab::Drivers => self.test_selected_driver_icd(),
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
        if self.task_busy() {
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

    /// Run the selected Vulkan ICD test on a worker thread.
    pub fn test_selected_driver_icd(&mut self) {
        if self.task_busy() {
            self.status = "a background task is already running".to_string();
            return;
        }
        let Some(name) = self
            .drivers
            .get(self.selected_driver)
            .map(|driver| driver.name.clone())
        else {
            self.status = "no driver selected".to_string();
            return;
        };
        let Some(guard) = self.task_lock.try_lock() else {
            self.status = "a background task is already running".to_string();
            return;
        };
        let paths = self.paths.clone();
        let (tx, rx) = mpsc::channel();

        self.close_modal();
        self.task_label = Some(format!("driver test: {name}"));
        self.task_rx = Some(rx);
        self.status = format!("driver test: {name} started");
        self.push_log(format!("── driver test: {name} ──"));
        self.start_progress();

        std::thread::spawn(move || {
            let _guard = guard;
            let report = test_driver_icd(&paths, &name);
            let message = match &report {
                Ok(report) => {
                    let verdict = if report.ok { "OK" } else { "FAILED" };
                    let message = format!("driver test {verdict}: {}", report.name);
                    let _ = tx.send(TaskEvent::DriverTest(report.clone()));
                    message
                }
                Err(err) => format!("driver test FAILED: {name}: {err}"),
            };
            let _ = tx.send(TaskEvent::Done(Ok(message)));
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

    /// Stop every Wine prefix in this deck, then sweep the Wine process family.
    pub fn kill_all_wine_now(&mut self) {
        let summary = tdeck_core::kill_all_wine(&self.paths);
        let message = if summary.failures.is_empty() {
            "killed all Wine processes".to_string()
        } else {
            format!("kill all failed: {}", summary.failures.join(", "))
        };
        self.status = message.clone();
        self.push_log(message);
        self.refresh_container_statuses();
    }

    /// Prompt for a one-key confirmation before deleting the selected game.
    pub fn request_delete_selected_game(&mut self) {
        let Some(game) = self.selected_game() else {
            self.status = "nothing to delete".to_string();
            return;
        };
        let id = game.id.clone();
        let title = game.title.clone();
        self.pending_game_delete_status = Some(std::mem::take(&mut self.status));
        self.pending_game_delete = Some(id);
        self.status = format!("delete game '{title}'? y = yes, n/Esc = cancel");
    }

    /// Apply a pending game deletion after confirmation.
    pub fn confirm_delete_game(&mut self) {
        let Some(id) = self.pending_game_delete.take() else {
            return;
        };
        self.pending_game_delete_status = None;
        match delete_game(&self.paths.games_dir(), &id) {
            Ok(_) => {
                let message = format!("game '{id}' deleted");
                self.status = message.clone();
                self.push_log(message);
                self.reload_games();
                self.refresh_components();
            }
            Err(err) => {
                let message = format!("could not delete game '{id}': {err}");
                self.status = message.clone();
                self.push_log(message);
            }
        }
    }

    /// Dismiss a pending game deletion and restore the previous status.
    pub fn cancel_delete_game(&mut self) {
        if self.pending_game_delete.take().is_some() {
            self.status = self.pending_game_delete_status.take().unwrap_or_default();
        }
    }

    /// Prompt for a one-key confirmation before deleting the selected container.
    pub fn request_delete_selected_container(&mut self) {
        let Some(name) = self
            .selected_container()
            .map(|container| container.name.clone())
        else {
            self.status = "no container selected".to_string();
            return;
        };
        self.pending_delete_status = Some(std::mem::take(&mut self.status));
        self.pending_delete = Some(name.clone());
        self.status = format!("delete '{name}'? y = yes, n/Esc = cancel");
    }

    /// Apply a pending container deletion after confirmation.
    pub fn confirm_delete_container(&mut self) {
        let Some(name) = self.pending_delete.take() else {
            return;
        };
        self.pending_delete_status = None;
        match delete_container(&self.paths, &name, false, &self.games) {
            Ok(()) => {
                let message = format!("container '{name}' deleted");
                self.status = message.clone();
                self.push_log(message);
            }
            Err(err) => {
                self.push_log(format!("could not delete container '{name}': {err}"));
                self.status = "delete failed — see Logs".to_string();
            }
        }
        self.reload_games();
        self.refresh_components();
    }

    /// Dismiss a pending container deletion and restore the previous status.
    pub fn cancel_delete_container(&mut self) {
        if self.pending_delete.take().is_some() {
            self.status = self.pending_delete_status.take().unwrap_or_default();
        }
    }

    pub fn open_version_picker(&mut self) {
        self.open_version_picker_with_refresh(false);
    }

    /// Re-run the selected hub source's release lookup, bypassing the cache.
    pub fn refresh_selected_hub_versions(&mut self) {
        self.open_version_picker_with_refresh(true);
    }

    fn open_version_picker_with_refresh(&mut self, force_refresh: bool) {
        if self.version_rx.is_some() {
            self.status = "releases are already loading".to_string();
            return;
        }
        // Refreshing an open picker reloads that same source; otherwise use the
        // highlighted hub row.
        let source = match self.version_picker.as_ref() {
            Some(picker) => picker.source.clone(),
            None => match self.selected_hub_source().cloned() {
                Some(source) => source,
                None => {
                    self.status = "no hub source selected".to_string();
                    return;
                }
            },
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
        if force_refresh {
            self.status = format!("refreshing releases for {name}");
            self.push_log(format!("── hub: refreshing releases for '{name}' ──"));
        } else {
            self.status = format!("fetching releases for {name}");
            self.push_log(format!("── hub: fetching releases for '{name}' ──"));
        }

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
                            .fetch_source_releases_cached(&source, 15, force_refresh)
                            .map_err(|err| err.to_string())
                    }
                }
                #[cfg(not(test))]
                {
                    let client = HubClient::new(&paths);
                    client
                        .fetch_source_releases_cached(&source, 15, force_refresh)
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
            KeyCode::Char('q') => {
                self.version_picker = None;
                self.should_quit = true;
            }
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
            KeyCode::Char('r') => self.refresh_selected_hub_versions(),
            _ => {}
        }
    }

    /// Install the highlighted release tag, pinned exactly.
    pub fn install_selected_version(&mut self) {
        if self.task_busy() {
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
        if self.task_busy() {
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

    /// Cycle the selected game's Wine runner and persist it.
    pub fn cycle_game_runner(&mut self, forward: bool) {
        let Some(game) = self.games.get(self.selected) else {
            return;
        };
        let title = game.title.clone();
        // `wine` and an empty value both resolve to the system runtime.
        let current = match game.runner.as_str() {
            "" | "wine" | "system" => "system".to_string(),
            other => other.to_string(),
        };
        let choices = self.runner_choices();
        let next = step(&choices, &current, forward);
        // Persist the implicit system runner as `wine`, the core default, so
        // TUI and GUI profiles are byte-identical for the same choice.
        self.games[self.selected].runner = if next == "system" {
            "wine".to_string()
        } else {
            next.clone()
        };
        let saved = save_game_profile(&self.paths.games_dir(), &self.games[self.selected]);
        match saved {
            Ok(_) => {
                let message = format!("'{title}' → runner {next}");
                self.status = message.clone();
                self.push_log(message);
            }
            Err(err) => {
                let message = format!("could not save profile: {err}");
                self.status = message.clone();
                self.push_log(message);
            }
        }
    }

    /// Cycle the selected game's DXVK build and persist it.
    pub fn cycle_game_dxvk(&mut self, forward: bool) {
        let Some(game) = self.games.get(self.selected) else {
            return;
        };
        let title = game.title.clone();
        let current = game.dxvk.clone().unwrap_or_else(|| "none".to_string());
        let choices = self.dxvk_choices();
        let next = step(&choices, &current, forward);
        let value = (next != "none").then_some(next.clone());
        self.games[self.selected].dxvk = value;
        let saved = save_game_profile(&self.paths.games_dir(), &self.games[self.selected]);
        match saved {
            Ok(_) => {
                let message = format!("'{title}' → dxvk {next}");
                self.status = message.clone();
                self.push_log(message);
            }
            Err(err) => {
                let message = format!("could not save profile: {err}");
                self.status = message.clone();
                self.push_log(message);
            }
        }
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

    /// Runner values shared by the game and container selectors: system plus
    /// installed Wine runners. Box64/FEX are CPU translators, not runners.
    fn runner_choices(&self) -> Vec<String> {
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

    /// Runner values shown in the container dropdowns.
    fn container_runner_choices(&self) -> Vec<String> {
        self.runner_choices()
    }

    /// DXVK values shared by the game and container selectors: none plus builds.
    fn dxvk_choices(&self) -> Vec<String> {
        let mut names = vec!["none".to_string()];
        for profile in &self.dxvk {
            if !names.iter().any(|name| name == &profile.name) {
                names.push(profile.name.clone());
            }
        }
        names
    }

    /// DXVK values shown in the container dropdowns.
    fn container_dxvk_choices(&self) -> Vec<String> {
        self.dxvk_choices()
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

    // ── tweaks editor ───────────────────────────────────────────────────────

    pub fn tweaks_editor_open(&self) -> bool {
        self.tweaks_editor.is_some()
    }

    /// Open the full Mod Menu / Engine Room editor for the active tab.
    pub fn open_tweaks_editor(&mut self) {
        match self.tab {
            Tab::Library => {
                let Some(game) = self.selected_game().cloned() else {
                    self.status = "nothing to tune".to_string();
                    return;
                };
                self.status = format!("editing tweaks for {}", game.title);
                self.tweaks_editor = Some(TweaksEditor::new(
                    format!("Tweaks — {}", game.title),
                    TweaksTarget::Game(self.selected),
                    game.tweaks,
                    game.env,
                    game.resolution,
                ));
            }
            Tab::Containers => {
                let Some(container) = self.selected_container().cloned() else {
                    self.status = "no container selected".to_string();
                    return;
                };
                let tweaks = container.default_tweaks.clone().unwrap_or_else(|| {
                    Tweaks::preset(container.default_perf_preset.unwrap_or_default())
                });
                let resolution = container
                    .default_resolution
                    .clone()
                    .unwrap_or_else(|| "1280x720".to_string());
                self.status = format!("editing tweaks for container '{}'", container.name);
                self.tweaks_editor = Some(TweaksEditor::new(
                    format!("Tweaks — container {}", container.name),
                    TweaksTarget::Container(container.name.clone()),
                    tweaks,
                    container.default_env.clone(),
                    resolution,
                ));
            }
            Tab::Drivers | Tab::Hub | Tab::Logs => {
                self.status = "tweaks are available on Library and Containers".to_string();
            }
        }
    }

    /// Route one key press while the tweaks editor is open.
    pub fn handle_tweaks_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.tweaks_editor = None;
                self.status = "tweaks closed".to_string();
                return;
            }
            KeyCode::Enter => {
                self.submit_tweaks();
                return;
            }
            _ => {}
        }

        let Some(editor) = self.tweaks_editor.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Up | KeyCode::BackTab => editor.move_active(-1),
            KeyCode::Down | KeyCode::Tab => editor.move_active(1),
            KeyCode::PageUp => editor.page(-(TWEAK_PAGE as isize)),
            KeyCode::PageDown => editor.page(TWEAK_PAGE as isize),
            KeyCode::Left | KeyCode::Right => {
                let forward = key.code == KeyCode::Right;
                let preset_active = editor.active_label() == Some("Preset");
                if editor.cycle_active(forward) {
                    if preset_active {
                        editor.apply_selected_preset();
                    } else if let Some(label) = editor.active_label().map(str::to_string) {
                        if TweaksEditor::preset_sensitive(&label) {
                            editor.mark_custom();
                        }
                    }
                }
            }
            KeyCode::Backspace => {
                let sensitive = editor
                    .active_label()
                    .is_some_and(TweaksEditor::preset_sensitive);
                editor.backspace();
                if sensitive {
                    editor.mark_custom();
                }
            }
            KeyCode::Char(c) => {
                let sensitive = editor
                    .active_label()
                    .is_some_and(TweaksEditor::preset_sensitive);
                editor.push_char(c);
                if sensitive {
                    editor.mark_custom();
                }
            }
            _ => {}
        }
    }

    /// Validate the open editor and persist it to the selected profile.
    pub fn submit_tweaks(&mut self) {
        let Some(mut editor) = self.tweaks_editor.take() else {
            return;
        };
        let (tweaks, env, resolution) = match parse_tweaks_editor(&editor) {
            Ok(parsed) => parsed,
            Err(message) => {
                editor.error = Some(message);
                self.tweaks_editor = Some(editor);
                return;
            }
        };
        match self.persist_tweaks(&editor.target, &tweaks, &env, &resolution) {
            Ok(message) => {
                self.status = message.clone();
                self.push_log(message);
            }
            Err(message) => {
                editor.error = Some(message);
                self.tweaks_editor = Some(editor);
            }
        }
    }

    fn persist_tweaks(
        &mut self,
        target: &TweaksTarget,
        tweaks: &Tweaks,
        env: &BTreeMap<String, String>,
        resolution: &str,
    ) -> std::result::Result<String, String> {
        match target {
            TweaksTarget::Game(index) => {
                let Some(mut game) = self.games.get(*index).cloned() else {
                    return Err("no game selected".to_string());
                };
                let resolution = resolution.trim();
                if !resolution.is_empty() {
                    validate_resolution(resolution)
                        .map_err(|err| format!("Resolution: {err}"))?;
                    game.resolution = resolution.to_string();
                }
                game.tweaks = tweaks.clone();
                game.env = env.clone();
                let title = game.title.clone();
                save_game_profile(&self.paths.games_dir(), &game)
                    .map_err(|err| format!("could not save profile: {err}"))?;
                self.reload_games();
                Ok(format!("tweaks saved to {title}"))
            }
            TweaksTarget::Container(name) => {
                let info = load_container(&self.paths, name)
                    .map_err(|err| format!("could not load container '{name}': {err}"))?;
                let mut defaults = ContainerDefaults::from_info(&info);
                defaults.perf_preset = Some(tweaks.perf_preset);
                let resolution = resolution.trim();
                if !resolution.is_empty() {
                    validate_resolution(resolution)
                        .map_err(|err| format!("Resolution: {err}"))?;
                    defaults.resolution = Some(resolution.to_string());
                }
                // Defaults first so the GUI preset stays in sync; tweaks and
                // env last so the explicit editor values are the final word.
                set_container_defaults(&self.paths, name, &defaults)
                    .map_err(|err| format!("could not save container defaults: {err}"))?;
                set_container_tweaks(&self.paths, name, Some(tweaks))
                    .map_err(|err| format!("could not save container tweaks: {err}"))?;
                set_container_env(&self.paths, name, env)
                    .map_err(|err| format!("could not save container env: {err}"))?;
                self.refresh_components();
                Ok(format!("tweaks saved to container '{name}'"))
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
            FormKind::AdHocExe => {
                let Some(container) = self.selected_container() else {
                    self.status = "no container selected".to_string();
                    return;
                };
                Form {
                    kind,
                    title: format!("Run .exe in {}", container.name),
                    fields: vec![field("Executable", "", "/sdcard/Download/game.exe")],
                    active: 0,
                    hint: "Enter run · Esc cancel".to_string(),
                    error: None,
                }
            }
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
            FormKind::AdHocExe => self.submit_ad_hoc_exe(form),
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
            Err(err) => self.fail_form(form, err.to_string()),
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

    fn submit_ad_hoc_exe(&mut self, form: Form) {
        let exe = form.value(0);
        if exe.is_empty() {
            return self.fail_form(form, "executable path is required");
        }
        let Some(container) = self
            .selected_container()
            .map(|container| container.name.clone())
        else {
            return self.fail_form(form, "no container selected");
        };
        let paths = self.paths.clone();
        let exe_path = PathBuf::from(&exe);
        self.tab = Tab::Logs;
        self.push_log(format!("── ad-hoc {exe} in {container} ──"));
        self.spawn_task("ad-hoc exe".to_string(), move |log| {
            run_ad_hoc_exe(&paths, &container, Path::new(&exe_path), None, None, log)
                .map(|status| format!("ad-hoc exited with {status}"))
                .map_err(|err| err.to_string())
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
        let Some(guard) = self.task_lock.try_lock() else {
            self.status = "a background task is already running".to_string();
            return;
        };
        let (tx, rx) = mpsc::channel();
        let log_tx = tx.clone();
        self.close_modal();
        self.task_label = Some(label.clone());
        self.task_rx = Some(rx);
        self.status = format!("{label} started");
        self.push_log(format!("task started: {label}"));
        self.start_progress();

        std::thread::spawn(move || {
            let _guard = guard;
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
        let Some(guard) = self.task_lock.try_lock() else {
            self.status = "a background task is already running".to_string();
            return;
        };
        let (tx, rx) = mpsc::channel();
        let log_tx = tx.clone();
        let progress_tx = tx.clone();
        self.close_modal();
        self.task_label = Some(label.clone());
        self.task_rx = Some(rx);
        self.status = format!("{label} started");
        self.push_log(format!("task started: {label}"));
        self.start_progress();

        std::thread::spawn(move || {
            let _guard = guard;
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
                TaskEvent::DriverTest(report) => {
                    let verdict = if report.ok { "OK" } else { "FAILED" };
                    self.push_log(format!("driver test {verdict}: {}", report.name));
                    self.driver_test_driver = report.name.clone();
                    self.driver_test = Some(report);
                }
                TaskEvent::Done(result) => {
                    finished = true;
                    self.task_lock.force_unlock();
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
                self.task_lock.force_unlock();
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
        self.runners = scan_all_runner_info(&self.paths);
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
        self.runners = scan_all_runner_info(&self.paths);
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
        if self.drivers.is_empty() {
            self.selected_driver = 0;
        } else {
            self.selected_driver = self.selected_driver.min(self.drivers.len() - 1);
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

// ── tweaks field plumbing ───────────────────────────────────────────────────

fn choice_field_strings(
    label: &str,
    value: &str,
    choices: Vec<String>,
    hint: &str,
) -> TweakField {
    let mut choices = choices;
    if !value.is_empty() && !choices.iter().any(|choice| choice == value) {
        choices.push(value.to_string());
    }
    TweakField {
        label: label.to_string(),
        value: value.to_string(),
        choices,
        hint: hint.to_string(),
        kind: TweakFieldKind::Choice,
    }
}

fn choice_field_static(
    label: &str,
    value: &str,
    choices: &[&str],
    hint: &str,
) -> TweakField {
    choice_field_strings(
        label,
        value,
        choices.iter().map(|choice| choice.to_string()).collect(),
        hint,
    )
}

fn text_field(label: &str, value: impl Into<String>, hint: &str) -> TweakField {
    TweakField {
        label: label.to_string(),
        value: value.into(),
        choices: Vec::new(),
        hint: hint.to_string(),
        kind: TweakFieldKind::Text,
    }
}

fn toggle_field(label: &str, on: bool, hint: &str) -> TweakField {
    choice_field_static(label, if on { "on" } else { "off" }, &["on", "off"], hint)
}

fn number_choices(max: u8) -> Vec<String> {
    (0..=max).map(|value| value.to_string()).collect()
}

fn preset_labels() -> Vec<String> {
    ENGINE_PRESETS
        .iter()
        .map(|preset| preset.label().to_string())
        .collect()
}

/// Every Mod Menu / Engine Room knob, in display order.
fn tweak_fields(
    tweaks: &Tweaks,
    env: &BTreeMap<String, String>,
    resolution: &str,
) -> Vec<TweakField> {
    let graphics = &tweaks.graphics;
    let box64 = &tweaks.box64;
    let wine = &tweaks.wine;
    let dlls = tweaks
        .dll_overrides
        .iter()
        .map(DllOverride::to_winedll)
        .collect::<Vec<_>>()
        .join(";");
    let extra_env = env
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(";");

    vec![
        choice_field_strings(
            "Preset",
            tweaks.perf_preset.label(),
            preset_labels(),
            "performance preset",
        ),
        choice_field_static("Resolution", resolution, RESOLUTIONS, "WIDTHxHEIGHT"),
        text_field(
            "TU_DEBUG",
            graphics.tu_debug.join(","),
            "comma separated Turnip debug flags",
        ),
        choice_field_static(
            "WSI present",
            &graphics.wsi_present_mode,
            PRESENT_MODES,
            "MESA_VK_WSI_PRESENT_MODE",
        ),
        toggle_field("Mesa no error", graphics.mesa_no_error, "MESA_NO_ERROR"),
        choice_field_static(
            "GL version",
            &graphics.gl_version_override,
            GL_VERSION_OVERRIDES,
            "MESA_GL_VERSION_OVERRIDE",
        ),
        choice_field_static(
            "GLSL version",
            &graphics.glsl_version_override,
            GLSL_VERSION_OVERRIDES,
            "MESA_GLSL_VERSION_OVERRIDE",
        ),
        text_field(
            "DXVK_HUD",
            graphics.dxvk_hud.join(","),
            "comma separated DXVK_HUD items",
        ),
        toggle_field("DXVK async", graphics.dxvk_async, "DXVK_ASYNC"),
        toggle_field(
            "State cache",
            graphics.dxvk_state_cache,
            "DXVK_STATE_CACHE",
        ),
        text_field(
            "Frame limit",
            graphics.dxvk_frame_rate.to_string(),
            "DXVK_FRAME_RATE, 0 = unlimited",
        ),
        text_field(
            "VKD3D_CONFIG",
            graphics.vkd3d_config.join(","),
            "comma separated VKD3D_CONFIG options",
        ),
        text_field("DPI", graphics.dpi.to_string(), "WINE_DPI"),
        choice_field_static(
            "Offscreen",
            &graphics.offscreen_mode,
            OFFSCREEN_MODES,
            "WINE_OFFSCREEN_MODE",
        ),
        text_field(
            "Video memory",
            graphics.video_memory_mb.to_string(),
            "WINE_VIDEO_MEMORY_MB",
        ),
        choice_field_static(
            "Mouse warp",
            &graphics.mouse_warp,
            MOUSE_WARP_MODES,
            "WINE_MOUSE_WARP",
        ),
        choice_field_strings(
            "BIGBLOCK",
            &box64.bigblock.to_string(),
            number_choices(3),
            "BOX64_DYNAREC_BIGBLOCK",
        ),
        choice_field_strings(
            "STRONGMEM",
            &box64.strongmem.to_string(),
            number_choices(3),
            "BOX64_DYNAREC_STRONGMEM",
        ),
        choice_field_strings(
            "SAFEFLAGS",
            &box64.safeflags.to_string(),
            number_choices(2),
            "BOX64_DYNAREC_SAFEFLAGS",
        ),
        toggle_field("FASTNAN", box64.fastnan, "BOX64_DYNAREC_FASTNAN"),
        toggle_field("FASTROUND", box64.fastround, "BOX64_DYNAREC_FASTROUND"),
        toggle_field("X87DOUBLE", box64.x87double, "BOX64_DYNAREC_X87DOUBLE"),
        toggle_field("WAIT", box64.wait, "BOX64_DYNAREC_WAIT"),
        toggle_field("CALLRET", box64.callret, "BOX64_DYNAREC_CALLRET"),
        toggle_field(
            "ALIGNED_ATOMICS",
            box64.aligned_atomics,
            "BOX64_DYNAREC_ALIGNED_ATOMICS",
        ),
        choice_field_strings(
            "LOG",
            &box64.log.to_string(),
            number_choices(3),
            "BOX64_DYNAREC_LOG",
        ),
        toggle_field("NOBANNER", box64.nobanner, "BOX64_NOBANNER"),
        toggle_field("SHOWSEGV", box64.showsegv, "BOX64_SHOWSEGV"),
        toggle_field("ESYNC", wine.esync, "WINEESYNC"),
        toggle_field("FSYNC", wine.fsync, "WINEFSYNC"),
        toggle_field(
            "LARGE_ADDRESS_AWARE",
            wine.large_address_aware,
            "WINE_LARGE_ADDRESS_AWARE",
        ),
        toggle_field(
            "STAGING_SHARED_MEMORY",
            wine.staging_shared_memory,
            "STAGING_SHARED_MEMORY",
        ),
        text_field(
            "CPU topology",
            wine.cpu_topology.clone(),
            "WINE_CPU_TOPOLOGY, e.g. 4:4,5,6,7",
        ),
        choice_field_static(
            "Audio backend",
            &wine.audio_backend,
            AUDIO_BACKENDS,
            "WINE_AUDIO_DRIVER",
        ),
        text_field(
            "Pulse latency",
            wine.pulse_latency_ms.to_string(),
            "PULSE_LATENCY_MSEC",
        ),
        text_field(
            "DLL overrides",
            dlls,
            "dll=mode;dll=mode, e.g. d3d11=n,b",
        ),
        text_field(
            "Env variables",
            extra_env,
            "KEY=VALUE;KEY=VALUE custom environment",
        ),
    ]
}

fn parse_choice(editor: &TweaksEditor, label: &str) -> std::result::Result<String, String> {
    let Some(field) = editor.field(label) else {
        return Err(format!("missing field {label}"));
    };
    if field.choices.iter().any(|choice| choice == &field.value) {
        Ok(field.value.clone())
    } else {
        Err(format!(
            "{label}: choose one of {} (got '{}')",
            field.choices.join(", "),
            field.value
        ))
    }
}

fn parse_toggle(editor: &TweaksEditor, label: &str) -> std::result::Result<bool, String> {
    match editor.get(label) {
        Some("on") => Ok(true),
        Some("off") => Ok(false),
        Some(other) => Err(format!("{label}: expected on or off, got '{other}'")),
        None => Err(format!("missing field {label}")),
    }
}

fn parse_number(editor: &TweaksEditor, label: &str) -> std::result::Result<u32, String> {
    let Some(raw) = editor.get(label) else {
        return Err(format!("missing field {label}"));
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(format!("{label}: enter a number"));
    }
    raw.parse::<u32>()
        .map_err(|_| format!("{label}: '{raw}' is not a number"))
}

fn parse_u8_range(
    editor: &TweaksEditor,
    label: &str,
    max: u8,
) -> std::result::Result<u8, String> {
    let value = parse_number(editor, label)?;
    if value > max as u32 {
        return Err(format!("{label}: must be 0..={max}, got {value}"));
    }
    Ok(value as u8)
}

fn parse_flag_list(
    raw: &str,
    label: &str,
    allowed: &[&str],
) -> std::result::Result<Vec<String>, String> {
    let mut values = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if !allowed.contains(&part) {
            return Err(format!(
                "{label}: unknown flag '{part}' (allowed: {})",
                allowed.join(", ")
            ));
        }
        if !values.iter().any(|value| value == part) {
            values.push(part.to_string());
        }
    }
    Ok(values)
}

fn parse_dll_overrides(raw: &str) -> std::result::Result<Vec<DllOverride>, String> {
    let mut entries: Vec<DllOverride> = Vec::new();
    for part in raw.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((dll, mode)) = part.split_once('=') else {
            return Err(format!("DLL overrides: '{part}' must look like dll=mode"));
        };
        let entry = DllOverride {
            dll: dll.trim().to_string(),
            mode: mode.trim().to_string(),
        };
        if !entry.is_valid() {
            return Err(format!(
                "DLL overrides: invalid '{part}' (dll name and mode n/b/d required)"
            ));
        }
        if let Some(index) = entries
            .iter()
            .position(|existing| existing.dll.eq_ignore_ascii_case(&entry.dll))
        {
            entries[index] = entry;
        } else {
            entries.push(entry);
        }
    }
    Ok(entries)
}

fn parse_env(raw: &str) -> std::result::Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for part in raw.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((key, value)) = part.split_once('=') else {
            return Err(format!(
                "Env variables: '{part}' must look like KEY=VALUE"
            ));
        };
        let key = key.trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        {
            return Err(format!("Env variables: invalid key '{key}'"));
        }
        env.insert(key.to_string(), value.trim().to_string());
    }
    Ok(env)
}

/// Turn the editor rows back into core types, with clear errors.
fn parse_tweaks_editor(
    editor: &TweaksEditor,
) -> std::result::Result<(Tweaks, BTreeMap<String, String>, String), String> {
    let mut tweaks = editor.tweaks.clone();

    let preset_label = editor.get("Preset").unwrap_or_default();
    tweaks.perf_preset = ENGINE_PRESETS
        .iter()
        .copied()
        .find(|preset| preset.label() == preset_label)
        .ok_or_else(|| format!("Preset: unknown preset '{preset_label}'"))?;

    let resolution = editor.get("Resolution").unwrap_or("").trim().to_string();
    if !resolution.is_empty() {
        validate_resolution(&resolution).map_err(|err| format!("Resolution: {err}"))?;
    }

    tweaks.graphics.tu_debug = parse_flag_list(
        editor.get("TU_DEBUG").unwrap_or(""),
        "TU_DEBUG",
        TU_DEBUG_FLAGS,
    )?;
    tweaks.graphics.wsi_present_mode = parse_choice(editor, "WSI present")?;
    tweaks.graphics.mesa_no_error = parse_toggle(editor, "Mesa no error")?;
    tweaks.graphics.gl_version_override = parse_choice(editor, "GL version")?;
    tweaks.graphics.glsl_version_override = parse_choice(editor, "GLSL version")?;
    tweaks.graphics.dxvk_hud = parse_flag_list(
        editor.get("DXVK_HUD").unwrap_or(""),
        "DXVK_HUD",
        DXVK_HUD_ITEMS,
    )?;
    tweaks.graphics.dxvk_async = parse_toggle(editor, "DXVK async")?;
    tweaks.graphics.dxvk_state_cache = parse_toggle(editor, "State cache")?;
    tweaks.graphics.dxvk_frame_rate = parse_number(editor, "Frame limit")?;
    tweaks.graphics.vkd3d_config = parse_flag_list(
        editor.get("VKD3D_CONFIG").unwrap_or(""),
        "VKD3D_CONFIG",
        VKD3D_OPTIONS,
    )?;
    tweaks.graphics.dpi = parse_number(editor, "DPI")?;
    tweaks.graphics.offscreen_mode = parse_choice(editor, "Offscreen")?;
    tweaks.graphics.video_memory_mb = parse_number(editor, "Video memory")?;
    tweaks.graphics.mouse_warp = parse_choice(editor, "Mouse warp")?;

    tweaks.box64.bigblock = parse_u8_range(editor, "BIGBLOCK", 3)?;
    tweaks.box64.strongmem = parse_u8_range(editor, "STRONGMEM", 3)?;
    tweaks.box64.safeflags = parse_u8_range(editor, "SAFEFLAGS", 2)?;
    tweaks.box64.fastnan = parse_toggle(editor, "FASTNAN")?;
    tweaks.box64.fastround = parse_toggle(editor, "FASTROUND")?;
    tweaks.box64.x87double = parse_toggle(editor, "X87DOUBLE")?;
    tweaks.box64.wait = parse_toggle(editor, "WAIT")?;
    tweaks.box64.callret = parse_toggle(editor, "CALLRET")?;
    tweaks.box64.aligned_atomics = parse_toggle(editor, "ALIGNED_ATOMICS")?;
    tweaks.box64.log = parse_u8_range(editor, "LOG", 3)?;
    tweaks.box64.nobanner = parse_toggle(editor, "NOBANNER")?;
    tweaks.box64.showsegv = parse_toggle(editor, "SHOWSEGV")?;

    tweaks.wine.esync = parse_toggle(editor, "ESYNC")?;
    tweaks.wine.fsync = parse_toggle(editor, "FSYNC")?;
    tweaks.wine.large_address_aware = parse_toggle(editor, "LARGE_ADDRESS_AWARE")?;
    tweaks.wine.staging_shared_memory = parse_toggle(editor, "STAGING_SHARED_MEMORY")?;
    tweaks.wine.cpu_topology = editor.get("CPU topology").unwrap_or("").trim().to_string();
    tweaks.wine.audio_backend = parse_choice(editor, "Audio backend")?;
    tweaks.wine.pulse_latency_ms = parse_number(editor, "Pulse latency")?;

    tweaks.dll_overrides = parse_dll_overrides(editor.get("DLL overrides").unwrap_or(""))?;
    let env = parse_env(editor.get("Env variables").unwrap_or(""))?;

    Ok((tweaks, env, resolution))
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

    type RecordedInstall = std::sync::Arc<std::sync::Mutex<Option<(String, Option<String>)>>>;

    fn app_with_games(names: &[&str]) -> (tempfile::TempDir, App) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = DeckPaths::new(tmp.path().join("deck"));
        paths.ensure_layout().unwrap();
        // Shadow host Wine installs so runner cycles only see test runners.
        for candidate in tdeck_core::system_wine_candidates() {
            let _ = std::fs::create_dir_all(paths.runners_dir().join(candidate.name));
        }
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

    fn set_tweak(editor: &mut TweaksEditor, label: &str, value: &str) {
        let index = editor
            .fields
            .iter()
            .position(|field| field.label == label)
            .unwrap_or_else(|| panic!("no tweak field named {label}"));
        editor.fields[index].value = value.to_string();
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
        while (app.task_busy() || app.version_picker.as_ref().is_some_and(|p| p.loading))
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
        assert_eq!(app.tab, Tab::Drivers);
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
        assert_eq!(app.tab, Tab::Drivers);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Containers);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Library);
    }

    #[test]
    fn tab_order_includes_drivers() {
        let (_tmp, app) = app_with_games(&["a"]);
        let order = [Tab::Library, Tab::Containers, Tab::Drivers, Tab::Hub, Tab::Logs];
        for (index, tab) in order.iter().enumerate() {
            assert_eq!(tab.number(), index + 1);
        }
        assert_eq!(Tab::Drivers.title(), "Drivers");
        assert_eq!(
            order.iter().map(|tab| tab.title()).collect::<Vec<_>>(),
            vec!["Library", "Containers", "Drivers", "Remote Hub", "Logs"]
        );
        assert!(!app.should_quit);
    }

    #[test]
    fn selecting_each_tab_sets_the_active_tab() {
        let (_tmp, mut app) = app_with_games(&["a"]);
        app.select_tab(Tab::Containers);
        assert_eq!(app.tab, Tab::Containers);
        assert_eq!(app.tab.number(), 2);
        app.select_tab(Tab::Drivers);
        assert_eq!(app.tab, Tab::Drivers);
        assert_eq!(app.tab.number(), 3);
        app.select_tab(Tab::Hub);
        assert_eq!(app.tab, Tab::Hub);
        assert_eq!(app.tab.number(), 4);
        app.select_tab(Tab::Logs);
        assert_eq!(app.tab, Tab::Logs);
        assert_eq!(app.tab.number(), 5);
        app.select_tab(Tab::Library);
        assert_eq!(app.tab, Tab::Library);
        assert_eq!(app.tab.number(), 1);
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
        let sources = builtin_sources();
        for name in [
            "hangover-termux",
            "box64-termux",
            "purple-turnip",
            "termux-desktop-turnip",
            "DXVK",
            "dxvk-sarek",
        ] {
            assert!(
                sources
                    .iter()
                    .any(|source| source.name.eq_ignore_ascii_case(name)),
                "missing builtin hub source {name}"
            );
        }
        for name in ["proton-wine", "wine-builds"] {
            assert!(
                !sources
                    .iter()
                    .any(|source| source.name.eq_ignore_ascii_case(name)),
                "unexpected builtin hub source {name}"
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
    fn refresh_selected_hub_versions_reloads_the_picker() {
        let (_tmp, mut app) = app_with_games(&[]);
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = calls.clone();
        app.release_hook = Some(std::sync::Arc::new(
            move |_source: &HubSource, limit: usize| {
                assert_eq!(limit, 15);
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(vec![release("v1.0.0", None)])
            },
        ));

        let selected_name = app.selected_hub_source().unwrap().name.clone();
        app.select_tab(Tab::Hub);
        app.open_version_picker();
        wait_for_idle(&mut app);

        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(app.version_picker_open());
        assert!(!app.version_picker.as_ref().unwrap().loading);

        app.refresh_selected_hub_versions();
        assert!(app.version_picker_open());
        assert_eq!(
            app.version_picker.as_ref().unwrap().source.name,
            selected_name
        );

        wait_for_idle(&mut app);

        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        let picker = app.version_picker.as_ref().unwrap();
        assert!(!picker.loading);
        assert!(picker.error.is_none());
        assert_eq!(picker.versions.len(), 1);
        assert_eq!(picker.source.name, selected_name);
        assert!(app
            .log
            .iter()
            .any(|line| line.contains("refreshing releases for")));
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

        let recorded: RecordedInstall = std::sync::Arc::new(std::sync::Mutex::new(None));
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
        assert!(app.task_busy());
        wait_for_idle(&mut app);
        assert!(!app.task_busy());
        assert_eq!(app.tab, Tab::Logs);

        let request = recorded.lock().unwrap().clone();
        assert_eq!(request, Some((source_name, Some("v2.1.3".to_string()))));
        assert!(app.log.iter().any(|line| line.contains("hook install")));
    }

    #[test]
    fn hub_picker_uses_the_highlighted_non_zero_source() {
        let (_tmp, mut app) = app_with_games(&[]);
        let index = app
            .hub_sources
            .iter()
            .position(|source| source.name == "purple-turnip")
            .expect("purple-turnip is in the catalogue");
        assert!(index > 0, "regression needs a non-zero row");
        for _ in 0..index {
            app.select_hub_next();
        }
        assert_eq!(app.selected_hub, index);
        assert_eq!(app.selected_hub_source().unwrap().name, "purple-turnip");

        let tags = ["v26.1.0", "v26.0.0"];
        app.release_hook = Some(std::sync::Arc::new(
            move |source: &HubSource, limit: usize| {
                assert_eq!(source.name, "purple-turnip");
                assert_eq!(limit, 15);
                Ok(tags
                    .iter()
                    .map(|tag| release(tag, None))
                    .collect::<Vec<_>>())
            },
        ));

        app.select_tab(Tab::Hub);
        app.open_version_picker();
        wait_for_idle(&mut app);

        let picker = app.version_picker.as_ref().expect("picker stays open");
        assert_eq!(picker.source.name, "purple-turnip");
        assert_eq!(picker.versions.len(), 2);
        let expected_tag = picker.versions[1].tag.clone();

        let recorded: RecordedInstall = std::sync::Arc::new(std::sync::Mutex::new(None));
        let recorder = recorded.clone();
        app.install_hook = Some(std::sync::Arc::new(
            move |source: &HubSource, version: Option<&str>, log: &mut dyn FnMut(&str)| {
                log("hook install");
                *recorder.lock().unwrap() =
                    Some((source.name.clone(), version.map(str::to_string)));
                Ok("installed".to_string())
            },
        ));

        app.version_picker.as_mut().unwrap().selected = 1;
        app.handle_version_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        wait_for_idle(&mut app);

        assert_eq!(
            recorded.lock().unwrap().clone(),
            Some(("purple-turnip".to_string(), Some(expected_tag)))
        );
    }

    #[test]
    fn latest_install_request_has_no_version() {
        let (_tmp, mut app) = app_with_games(&[]);
        let source_name = app.selected_hub_source().unwrap().name.clone();
        let recorded: RecordedInstall = std::sync::Arc::new(std::sync::Mutex::new(None));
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
    fn q_quits_while_version_picker_is_open() {
        let (_tmp, mut app) = app_with_games(&[]);
        let hook_versions = vec![release("v1.0.0", None)];
        app.release_hook = Some(std::sync::Arc::new(
            move |_source: &HubSource, _limit: usize| Ok(hook_versions.clone()),
        ));

        app.select_tab(Tab::Hub);
        app.open_version_picker();
        assert!(app.version_picker_open());
        wait_for_idle(&mut app);
        assert!(app.version_picker_open());

        app.handle_version_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));

        assert!(app.should_quit);
        assert!(!app.version_picker_open());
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
    fn tweaks_editor_applies_preset_and_persists_game_fields() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        app.open_tweaks_editor();
        assert!(app.tweaks_editor_open());

        {
            let editor = app.tweaks_editor.as_mut().expect("editor open");
            set_tweak(editor, "Preset", "Overdrive");
            editor.apply_selected_preset();
            set_tweak(editor, "WAIT", "on");
            editor.mark_custom();
            set_tweak(editor, "TU_DEBUG", "sysmem,flushall");
            editor.mark_custom();
            set_tweak(editor, "DLL overrides", "d3d11=n,b;dxgi=d");
            set_tweak(editor, "Env variables", "MY_VAR=42;OTHER=1");
        }

        app.submit_tweaks();
        assert!(!app.tweaks_editor_open());

        let (games, errors) = load_games_report(&app.paths.games_dir());
        assert!(errors.is_empty(), "{errors:?}");
        let game = &games[0];
        // Rows inherited from Overdrive survive the later Custom edits.
        assert_eq!(game.tweaks.perf_preset, PerfPreset::Custom);
        assert_eq!(game.tweaks.box64.bigblock, 3);
        assert_eq!(game.tweaks.box64.strongmem, 0);
        assert_eq!(game.tweaks.box64.safeflags, 0);
        assert_eq!(game.tweaks.graphics.wsi_present_mode, "immediate");
        assert_eq!(game.tweaks.graphics.dxvk_frame_rate, 0);
        assert!(game.tweaks.box64.wait);
        assert_eq!(
            game.tweaks.graphics.tu_debug,
            vec!["sysmem".to_string(), "flushall".to_string()]
        );
        assert!(game
            .tweaks
            .dll_overrides
            .iter()
            .any(|entry| entry.dll == "d3d11" && entry.mode == "n,b"));
        assert!(game
            .tweaks
            .dll_overrides
            .iter()
            .any(|entry| entry.dll == "dxgi" && entry.mode == "d"));
        assert_eq!(game.env.get("MY_VAR").map(String::as_str), Some("42"));
        assert_eq!(game.env.get("OTHER").map(String::as_str), Some("1"));
        assert_eq!(app.selected_game().unwrap().tweaks, game.tweaks);
    }

    #[test]
    fn tweaks_editor_persists_container_values_and_keeps_defaults() {
        let (_tmp, mut app) = app_with_games(&[]);

        let info = load_container(&app.paths, "default").unwrap();
        let mut seeded = ContainerDefaults::from_info(&info);
        seeded.driver = Some("turnip".to_string());
        seeded.dxvk = Some("sarek".to_string());
        seeded.resolution = Some("1024x768".to_string());
        seeded.perf_preset = Some(PerfPreset::Battery);
        set_container_defaults(&app.paths, "default", &seeded).unwrap();
        app.refresh_components();

        app.select_tab(Tab::Containers);
        assert_eq!(app.selected_container().unwrap().name, "default");
        app.open_tweaks_editor();
        {
            let editor = app.tweaks_editor.as_mut().expect("editor open");
            set_tweak(editor, "Preset", "Overdrive");
            editor.apply_selected_preset();
            set_tweak(editor, "DPI", "120");
            editor.mark_custom();
            set_tweak(editor, "TU_DEBUG", "sysmem");
            editor.mark_custom();
            set_tweak(editor, "Resolution", "1600x720");
            set_tweak(editor, "Env variables", "CONTAINER_VAR=yes");
        }

        app.submit_tweaks();
        assert!(!app.tweaks_editor_open());

        let info = load_container(&app.paths, "default").unwrap();
        let tweaks = info.default_tweaks.as_ref().expect("container tweaks");
        assert_eq!(tweaks.perf_preset, PerfPreset::Custom);
        assert_eq!(tweaks.graphics.dpi, 120);
        assert_eq!(tweaks.graphics.tu_debug, vec!["sysmem".to_string()]);
        assert_eq!(
            info.default_env.get("CONTAINER_VAR").map(String::as_str),
            Some("yes")
        );
        assert_eq!(info.default_perf_preset, Some(PerfPreset::Custom));
        assert_eq!(info.default_driver.as_deref(), Some("turnip"));
        assert_eq!(info.default_dxvk.as_deref(), Some("sarek"));
        assert_eq!(info.default_resolution.as_deref(), Some("1600x720"));
    }

    #[test]
    fn tweaks_editor_reports_invalid_env_instead_of_panicking() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        app.open_tweaks_editor();
        set_tweak(app.tweaks_editor.as_mut().unwrap(), "Env variables", "BAD-KEY=1");

        app.submit_tweaks();

        let editor = app.tweaks_editor.as_ref().expect("editor stays open");
        let error = editor.error.as_deref().unwrap_or("");
        assert!(error.contains("Env variables"), "{error}");
        assert!(error.contains("invalid key"), "{error}");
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
        while app.task_busy() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            app.poll_launch();
        }
        assert!(!app.task_busy(), "import task did not finish");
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

    #[test]
    fn ad_hoc_modal_requires_a_container() {
        let (_tmp, mut app) = app_with_games(&[]);
        app.containers.clear();
        app.selected_container = 0;

        app.open_modal(FormKind::AdHocExe);

        assert!(!app.modal_open());
        assert_eq!(app.status, "no container selected");
    }

    #[test]
    fn ad_hoc_modal_has_a_path_field() {
        let (_tmp, mut app) = app_with_games(&[]);

        app.open_modal(FormKind::AdHocExe);

        let form = app.modal.as_ref().expect("modal is open");
        assert_eq!(form.title, "Run .exe in default");
        assert_eq!(form.fields.len(), 1);
        assert_eq!(form.fields[0].label, "Executable");
        assert_eq!(form.fields[0].hint, "/sdcard/Download/game.exe");
    }

    fn select_container_named(app: &mut App, name: &str) {
        app.select_tab(Tab::Containers);
        app.selected_container = app
            .containers
            .iter()
            .position(|container| container.name == name)
            .unwrap_or_else(|| panic!("container {name} is not listed"));
    }

    #[test]
    fn panicking_task_worker_releases_the_lock() {
        let lock = tdeck_core::TaskLock::new();
        let worker = lock.clone();
        let handle = std::thread::spawn(move || {
            let _guard = worker.try_lock().expect("task lock acquired");
            panic!("worker panicked");
        });
        assert!(handle.join().is_err(), "worker should have panicked");
        assert!(!lock.is_busy(), "lock stayed held after the panic");
    }

    #[test]
    fn delete_key_prompts_before_removing_a_container() {
        let (_tmp, mut app) = app_with_games(&[]);
        create_container(&app.paths, "extra", WineArch::Win64).unwrap();
        app.reload_games();
        select_container_named(&mut app, "extra");

        crate::handle_key(&mut app, KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));

        assert_eq!(app.pending_delete.as_deref(), Some("extra"));
        assert!(app.status.contains("delete 'extra'"));
        assert!(app.paths.containers_dir().join("extra").is_dir());
    }

    #[test]
    fn canceling_a_container_delete_keeps_the_directory() {
        let (_tmp, mut app) = app_with_games(&[]);
        create_container(&app.paths, "extra", WineArch::Win64).unwrap();
        app.reload_games();
        select_container_named(&mut app, "extra");

        crate::handle_key(&mut app, KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert!(app.pending_delete.is_some());
        // An unrelated key also cancels the pending delete.
        crate::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
        );
        assert!(app.pending_delete.is_none());
        assert!(app.paths.containers_dir().join("extra").is_dir());

        crate::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        );
        assert!(app.pending_delete.is_some());
        crate::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        );
        assert!(app.pending_delete.is_none());
        assert!(app.paths.containers_dir().join("extra").is_dir());
        assert!(app
            .containers
            .iter()
            .any(|container| container.name == "extra"));
    }

    #[test]
    fn confirming_a_container_delete_reassigns_its_games() {
        let (_tmp, mut app) = app_with_games(&["uses-extra"]);
        create_container(&app.paths, "extra", WineArch::Win64).unwrap();
        app.games[0].container = "extra".to_string();
        save_game(&app.paths.games_dir(), &app.games[0]).unwrap();
        app.reload_games();
        select_container_named(&mut app, "extra");

        crate::handle_key(&mut app, KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(app.pending_delete.as_deref(), Some("extra"));
        crate::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        );

        assert!(app.pending_delete.is_none());
        assert!(!app.paths.containers_dir().join("extra").is_dir());
        let (games, errors) = load_games_report(&app.paths.games_dir());
        assert!(errors.is_empty(), "{errors:?}");
        let saved = games
            .iter()
            .find(|game| game.id == "uses-extra")
            .expect("game profile is still on disk");
        assert_eq!(saved.container, "default");
    }

    #[test]
    fn deleting_a_game_prompts_then_removes_the_toml() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        let path = app.paths.games_dir().join("demo.toml");
        assert!(path.is_file());

        crate::handle_key(&mut app, KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));

        assert_eq!(app.pending_game_delete.as_deref(), Some("demo"));
        assert!(app.status.contains("delete game"));
        assert!(path.is_file());

        crate::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        );

        assert!(app.pending_game_delete.is_none());
        assert!(!path.is_file());
        assert!(app.games.is_empty());
        assert!(app
            .log
            .iter()
            .any(|line| line.contains("game 'demo' deleted")));
    }

    #[test]
    fn canceling_a_game_delete_keeps_the_toml() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        let path = app.paths.games_dir().join("demo.toml");

        crate::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        );
        assert_eq!(app.pending_game_delete.as_deref(), Some("demo"));
        crate::handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.pending_game_delete.is_none());
        assert!(path.is_file());
        assert_eq!(app.games.len(), 1);

        app.request_delete_selected_game();
        crate::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        );
        assert!(app.pending_game_delete.is_none());
        assert!(path.is_file());
        assert_eq!(app.games.len(), 1);
    }

    #[test]
    fn cycling_game_runner_persists_and_wraps() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        add_runner(&app, "wine-builds-11.23");
        app.refresh_components();

        app.games[0].runner = "wine".to_string();
        save_game(&app.paths.games_dir(), &app.games[0]).unwrap();

        app.cycle_game_runner(true);
        assert_eq!(app.games[0].runner, "wine-builds-11.23");
        assert!(app.status.contains("runner wine-builds-11.23"));
        let (games, _) = load_games_report(&app.paths.games_dir());
        assert_eq!(games[0].runner, "wine-builds-11.23");

        app.cycle_game_runner(true);
        assert_eq!(app.games[0].runner, "wine");
        let (games, _) = load_games_report(&app.paths.games_dir());
        assert_eq!(games[0].runner, "wine");
    }

    #[test]
    fn cycling_game_dxvk_persists_and_wraps() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        add_dxvk(&app, "sarek");
        app.refresh_components();

        app.games[0].dxvk = None;
        save_game(&app.paths.games_dir(), &app.games[0]).unwrap();

        app.cycle_game_dxvk(true);
        assert_eq!(app.games[0].dxvk.as_deref(), Some("sarek"));
        assert!(app.status.contains("dxvk sarek"));
        let (games, _) = load_games_report(&app.paths.games_dir());
        assert_eq!(games[0].dxvk.as_deref(), Some("sarek"));

        app.cycle_game_dxvk(true);
        assert_eq!(app.games[0].dxvk, None);
        let (games, _) = load_games_report(&app.paths.games_dir());
        assert_eq!(games[0].dxvk, None);
    }

    #[test]
    fn killing_all_wine_sets_status_without_a_real_wineserver() {
        let (_tmp, mut app) = app_with_games(&[]);

        app.kill_all_wine_now();

        assert!(!app.status.is_empty());
        assert!(!app.status.contains("os error 2"));
        assert!(
            app.status.contains("killed all Wine processes")
                || app.status.contains("kill all failed")
        );
    }
}
