//! Mutable state of the terminal launcher.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tdeck_core::config::{delete_game, load_games_report, save_game, save_game_profile};
use tdeck_core::container_runner::{
    container_status as query_container_status, kill_container, launch_container_desktop_with,
    launch_container_tool_with, ContainerLaunchOptions, ContainerStatus, ContainerTool,
};
use tdeck_core::containers::{
    add_drive_map, clone_container, create_container_with, delete_container, load_container,
    remove_drive_map, scan_containers, set_container_defaults, set_container_driver,
    set_container_dxvk, set_container_env, set_container_runner, set_container_tweaks,
    set_services_mode, set_windows_version, ContainerDefaults,
};
use tdeck_core::discover::{auto_discover, import_path};
use tdeck_core::drivers::scan_drivers;
use tdeck_core::dxvk::scan_dxvk;
use tdeck_core::hub::{
    available_sources, builtin_sources, catalog_entries_to_releases, fetch_source_catalog_cached,
    filter_catalog, source_is_catalog, CatalogCategory, CatalogEntry, DownloadProgress, HubClient,
    HubKind, HubSource, ReleaseVersion,
};
use tdeck_core::launch::launch_game;
use tdeck_core::models::validate_resolution;
use tdeck_core::runners::scan_all_runner_info;
use tdeck_core::session::{detect, SessionInfo};
use tdeck_core::tweaks::{
    DllOverride, PerfPreset, Tweaks, AUDIO_BACKENDS, DXVK_HUD_ITEMS, ENGINE_PRESETS,
    GLSL_VERSION_OVERRIDES, GL_VERSION_OVERRIDES, MOUSE_WARP_MODES, OFFSCREEN_MODES, PRESENT_MODES,
    RESOLUTIONS, TU_DEBUG_FLAGS, VKD3D_OPTIONS, WINDOWS_VERSIONS,
};
use tdeck_core::util::DEFAULT_ALBUM_RESOLUTION;
use tdeck_core::x11::X11Backend;
use tdeck_core::{
    run_ad_hoc_exe_with, test_driver_icd, DeckPaths, DriverProfile, DriverTestReport, DxvkProfile,
    GameConfig, Result, RunnerKind, WineArch,
};

/// How long a completed (`Done`) progress bar stays visible before it clears.
const PROGRESS_DONE_LINGER: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Launch,
    Containers,
    Drivers,
    Settings,
    Hub,
    Logs,
}

impl Tab {
    pub fn title(self) -> &'static str {
        match self {
            Self::Launch => "Launch & Games",
            Self::Containers => "Containers",
            Self::Drivers => "Drivers",
            Self::Settings => "Settings & Tweaks",
            Self::Hub => "Remote Hub",
            Self::Logs => "Logs",
        }
    }

    /// Label used by the medium density tab strip.
    pub fn medium_title(self) -> &'static str {
        match self {
            Self::Launch => "Launch",
            Self::Containers => "Containers",
            Self::Drivers => "Drivers",
            Self::Settings => "Tweaks",
            Self::Hub => "Hub",
            Self::Logs => "Logs",
        }
    }

    /// Label used by the compact density tab strip.
    pub fn compact_title(self) -> &'static str {
        match self {
            Self::Launch => "Run",
            Self::Containers => "Box",
            Self::Drivers => "Drv",
            Self::Settings => "Cfg",
            Self::Hub => "Hub",
            Self::Logs => "Log",
        }
    }

    /// One-based tab number shown in the tab bar and bound to `1`-`6`.
    pub fn number(self) -> u8 {
        match self {
            Self::Launch => 1,
            Self::Containers => 2,
            Self::Drivers => 3,
            Self::Settings => 4,
            Self::Hub => 5,
            Self::Logs => 6,
        }
    }

    pub const ALL: [Tab; 6] = [
        Tab::Launch,
        Tab::Containers,
        Tab::Drivers,
        Tab::Settings,
        Tab::Hub,
        Tab::Logs,
    ];

    fn next(self) -> Self {
        match self {
            Self::Launch => Self::Containers,
            Self::Containers => Self::Drivers,
            Self::Drivers => Self::Settings,
            Self::Settings => Self::Hub,
            Self::Hub => Self::Logs,
            Self::Logs => Self::Launch,
        }
    }

    fn previous(self) -> Self {
        match self {
            Self::Launch => Self::Logs,
            Self::Containers => Self::Launch,
            Self::Drivers => Self::Containers,
            Self::Settings => Self::Drivers,
            Self::Hub => Self::Settings,
            Self::Logs => Self::Hub,
        }
    }
}

/// Which cockpit region currently owns keyboard focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Sidebar,
    Workspace,
    Inspector,
}

/// Interaction mode shown in the status-bar pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Edit,
    Busy,
}

/// Severity filter for the log pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

    /// Classify a log line by substring. Error wins over warning.
    fn level(line: &str) -> LogFilter {
        let lower = line.to_ascii_lowercase();
        if lower.contains("error")
            || lower.contains("failed")
            || lower.contains("failure")
            || lower.contains("panic")
            || lower.contains("could not")
        {
            LogFilter::Error
        } else if lower.contains("warn")
            || lower.contains("stderr")
            || lower.contains("missing")
            || lower.contains("deprecated")
        {
            LogFilter::Warn
        } else {
            LogFilter::Info
        }
    }

    pub fn matches(self, line: &str) -> bool {
        match self {
            Self::All => true,
            Self::Info => Self::level(line) == Self::Info,
            // Warn shows warnings and errors, matching growing severity.
            Self::Warn => matches!(Self::level(line), Self::Warn | Self::Error),
            Self::Error => Self::level(line) == Self::Error,
        }
    }
}

/// Per-launch overrides edited in the cockpit.
#[derive(Clone, Debug, Default)]
pub struct LaunchOptions {
    pub runner: Option<String>,
    pub driver: Option<String>,
    pub dxvk: Option<String>,
    pub resolution: String,
    pub x11: X11Backend,
}

/// Input style for one settings row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingKind {
    Toggle,
    Choice,
    Text,
    Number,
    Action,
}

/// One flat row in the settings cockpit.
#[derive(Clone, Debug)]
pub struct SettingRow {
    pub section: &'static str,
    pub label: String,
    pub value: String,
    pub kind: SettingKind,
    pub help: String,
}

/// Which search box `/` currently edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchField {
    Games,
    Containers,
    Drivers,
    Hub,
}

const SECTION_CONTAINER: &str = "Container";
const SECTION_ENGINE: &str = "Engine & Tweaks";
const SECTION_BOX64: &str = "Box64 & Wine";
const SECTION_X11: &str = "Termux:X11";
const SECTION_ENV: &str = "Environment";
const SECTION_SYSTEM: &str = "System";

/// Rows scrolled per page in the settings pane before the UI adjusts.
const SETTINGS_WINDOW: usize = 12;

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
    EditSetting,
    EnvEntry,
    CloneContainer,
    DriveMap,
    DllOverride,
}

/// What an editor form writes back to when it is submitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormTarget {
    /// Index into [`App::settings_rows`] captured when the form opened.
    Setting(usize),
    /// Container default environment entry; `None` adds a new key.
    ContainerEnv(Option<String>),
    /// Selected game environment entry; `None` adds a new key.
    GameEnv(Option<String>),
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
    /// Destination for settings/environment editors.
    pub target: Option<FormTarget>,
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
        self.fields
            .get(self.active)
            .map(|field| field.label.as_str())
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
        let index = field
            .choices
            .iter()
            .position(|choice| choice == &field.value);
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
    pub hub_category: CatalogCategory,
    pub hub_search: String,
    pub hub_catalog: Vec<CatalogEntry>,
    hub_catalog_source: Option<String>,
    pub version_picker: Option<VersionPicker>,
    pub tab: Tab,
    pub focus: Pane,
    pub help_open: bool,
    pub sidebar_open: bool,
    /// Set once the user toggles the sidebar, so the width breakpoints stop
    /// choosing its default visibility.
    pub sidebar_user_toggled: bool,
    /// Whether the medium/narrow inspector pane uses its expanded height.
    pub inspector_expanded: bool,
    pub game_search: String,
    pub container_search: String,
    pub driver_search: String,
    pub search_focus: Option<SearchField>,
    pub ad_hoc_exe: String,
    pub ad_hoc_status: Option<String>,
    pub benchmark_hud: bool,
    pub launch_options: LaunchOptions,
    pub settings_rows: Vec<SettingRow>,
    pub settings_index: usize,
    pub settings_scroll: usize,
    pub log_filter: LogFilter,
    pub log_scroll: usize,
    pub telemetry: Option<tdeck_core::TelemetrySnapshot>,
    pub doctor_lines: Vec<String>,
    pub libgl_dri3_disable: bool,
    last_telemetry: Instant,
    doctor_rx: Option<Receiver<Vec<String>>>,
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
            log.push(format!("profile error in {}: {err}", display_path(path)));
        }
        if games.is_empty() {
            log.push(format!(
                "no games in {}; press 'a' to add one",
                display_path(&paths.games_dir())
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
            hub_category: CatalogCategory::All,
            hub_search: String::new(),
            hub_catalog: Vec::new(),
            hub_catalog_source: None,
            version_picker: None,
            tab: Tab::Launch,
            focus: Pane::Workspace,
            help_open: false,
            sidebar_open: true,
            sidebar_user_toggled: false,
            inspector_expanded: true,
            game_search: String::new(),
            container_search: String::new(),
            driver_search: String::new(),
            search_focus: None,
            ad_hoc_exe: String::new(),
            ad_hoc_status: None,
            benchmark_hud: false,
            launch_options: LaunchOptions::default(),
            settings_rows: Vec::new(),
            settings_index: 0,
            settings_scroll: 0,
            log_filter: LogFilter::All,
            log_scroll: 0,
            telemetry: None,
            doctor_lines: Vec::new(),
            libgl_dri3_disable: false,
            last_telemetry: Instant::now(),
            doctor_rx: None,
            should_quit: false,
            log,
            errors: errors
                .iter()
                .map(|(path, err)| format!("{}: {err}", display_path(path)))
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
        app.sync_launch_options();
        app.rebuild_settings();
        Ok(app)
    }

    pub fn selected_game(&self) -> Option<&GameConfig> {
        self.games.get(self.selected)
    }

    pub fn selected_container(&self) -> Option<&tdeck_core::ContainerInfo> {
        self.containers.get(self.selected_container)
    }

    /// Contract alias for the highlighted container.
    pub fn selected_container_info(&self) -> Option<&tdeck_core::ContainerInfo> {
        self.selected_container()
    }

    /// Name of the driver highlighted in the Drivers tab.
    pub fn selected_driver_name(&self) -> Option<&str> {
        self.drivers
            .get(self.selected_driver)
            .map(|driver| driver.name.as_str())
    }

    /// Number of containers currently reporting live Wine processes.
    pub fn running_count(&self) -> usize {
        self.container_statuses
            .iter()
            .filter(|status| status.running)
            .count()
    }

    /// Whether a background maintenance task currently holds the task lock.
    pub fn task_busy(&self) -> bool {
        self.task_lock.is_busy()
    }

    pub fn selected_hub_source(&self) -> Option<&HubSource> {
        self.hub_sources.get(self.selected_hub)
    }

    pub fn hub_category_label(&self) -> &'static str {
        self.hub_category.label()
    }

    /// Advance the catalogue category filter and reload the selected source.
    pub fn cycle_hub_category(&mut self) {
        let categories = CatalogCategory::ALL;
        let index = categories
            .iter()
            .position(|category| *category == self.hub_category)
            .unwrap_or(0);
        self.hub_category = categories[(index + 1) % categories.len()];
        self.reload_hub_catalog(false);
    }

    /// Filtered catalogue entries for the selected source, or empty when the
    /// selected source is not a catalogue.
    pub fn filtered_hub_catalog(&self) -> Vec<CatalogEntry> {
        let Some(source) = self.selected_hub_source() else {
            return Vec::new();
        };
        if !source_is_catalog(source) {
            return Vec::new();
        }
        filter_catalog(&self.hub_catalog, self.hub_category, &self.hub_search)
    }

    /// Fetch and cache the selected catalogue source's entries.
    pub fn reload_hub_catalog(&mut self, force: bool) {
        let Some(source) = self.selected_hub_source().cloned() else {
            self.hub_catalog.clear();
            self.hub_catalog_source = None;
            return;
        };
        if !source_is_catalog(&source) {
            self.hub_catalog.clear();
            self.hub_catalog_source = None;
            return;
        }
        match fetch_source_catalog_cached(&self.paths, &source, force) {
            Ok(entries) => {
                self.hub_catalog = entries;
                self.hub_catalog_source = Some(source.name);
            }
            Err(err) => {
                self.hub_catalog.clear();
                self.hub_catalog_source = None;
                self.status = format!("catalog lookup failed: {err}");
                self.push_log(format!(
                    "hub: catalog lookup failed for '{}': {err}",
                    source.name
                ));
            }
        }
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
            self.sync_launch_options();
        }
    }

    /// Move the container highlight up, clamped at zero.
    pub fn select_container_previous(&mut self) {
        self.selected_container = self.selected_container.saturating_sub(1);
        self.sync_launch_options();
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
        let previous = self.selected_hub;
        if !self.hub_sources.is_empty() {
            self.selected_hub = (self.selected_hub + 1).min(self.hub_sources.len() - 1);
        }
        if self.selected_hub != previous {
            self.reload_hub_catalog(false);
        }
    }

    /// Move the hub highlight up, clamped at zero.
    pub fn select_hub_previous(&mut self) {
        let previous = self.selected_hub;
        self.selected_hub = self.selected_hub.saturating_sub(1);
        if self.selected_hub != previous {
            self.reload_hub_catalog(false);
        }
    }

    /// Move the highlight for the active tab. Logs has no list.
    pub fn select_active_next(&mut self) {
        self.nav_next();
    }

    /// Move the highlight for the active tab. Logs has no list.
    pub fn select_active_previous(&mut self) {
        self.nav_previous();
    }

    pub fn select_tab(&mut self, tab: Tab) {
        self.set_tab(tab);
    }

    pub fn next_tab(&mut self) {
        self.set_tab(self.tab.next());
    }

    pub fn previous_tab(&mut self) {
        self.set_tab(self.tab.previous());
    }

    /// Switch cockpit tab, refresh container state, and rebuild settings for
    /// the new target (game profile on Launch, container elsewhere). Selections
    /// are clamped so a stale hub/driver index never points past its list.
    pub fn set_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.search_focus = None;
        if tab == Tab::Containers {
            self.refresh_container_statuses();
        }
        if tab == Tab::Hub {
            self.reload_hub_catalog(false);
        }
        self.clamp_selection();
        self.rebuild_settings();
    }

    /// Cycle the sidebar/pane focus triangle.
    pub fn next_pane(&mut self) {
        self.focus = match self.focus {
            Pane::Sidebar => Pane::Workspace,
            Pane::Workspace => Pane::Inspector,
            Pane::Inspector => Pane::Sidebar,
        };
        if self.focus == Pane::Sidebar && !self.sidebar_open {
            self.focus = Pane::Workspace;
        }
    }

    pub fn previous_pane(&mut self) {
        self.focus = match self.focus {
            Pane::Sidebar => Pane::Inspector,
            Pane::Workspace => Pane::Sidebar,
            Pane::Inspector => Pane::Workspace,
        };
        if self.focus == Pane::Sidebar && !self.sidebar_open {
            self.focus = Pane::Workspace;
        }
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_user_toggled = true;
        self.sidebar_open = !self.sidebar_open;
        if !self.sidebar_open && self.focus == Pane::Sidebar {
            self.focus = Pane::Workspace;
        }
    }

    /// Apply the width-driven default for the sidebar until the user toggles it.
    pub fn update_width(&mut self, cols: u16) {
        if !self.sidebar_user_toggled {
            self.sidebar_open = cols >= 105;
        }
    }

    /// Flip the medium/narrow inspector between expanded and compact heights.
    pub fn toggle_inspector(&mut self) {
        self.inspector_expanded = !self.inspector_expanded;
        self.status = if self.inspector_expanded {
            "inspector expanded".to_string()
        } else {
            "inspector compact".to_string()
        };
    }

    pub fn toggle_help(&mut self) {
        self.help_open = !self.help_open;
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
    /// the selected Vulkan ICD on Drivers, or open the release picker for the
    /// highlighted hub source on Hub. Settings and Logs have no Enter action.
    pub fn enter_active_tab(&mut self) {
        match self.tab {
            Tab::Launch => self.request_launch(),
            Tab::Containers => self.launch_selected_container_desktop(),
            Tab::Drivers => self.test_selected_driver_icd(),
            Tab::Settings => self.activate_setting(),
            Tab::Hub => self.open_version_picker(),
            Tab::Logs => {}
        }
    }

    /// Context-sensitive Enter for the focused pane.
    pub fn enter_active(&mut self) {
        match self.focus {
            Pane::Sidebar => self.focus = Pane::Workspace,
            Pane::Workspace | Pane::Inspector => self.enter_active_tab(),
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

    /// Options passed to every direct container launch.
    pub fn container_launch_options(&self) -> ContainerLaunchOptions {
        ContainerLaunchOptions {
            runner: self
                .launch_options
                .runner
                .clone()
                .filter(|value| !value.trim().is_empty() && value != "system"),
            driver: self
                .launch_options
                .driver
                .clone()
                .filter(|value| !value.trim().is_empty() && value != "system"),
            dxvk: self
                .launch_options
                .dxvk
                .clone()
                .filter(|value| !value.trim().is_empty()),
            resolution: Some(self.launch_options.resolution.clone())
                .filter(|value| !value.trim().is_empty()),
            x11_backend: Some(self.launch_options.x11),
            extra_env: BTreeMap::new(),
        }
    }

    /// Copy the selected container's persisted defaults into the launch editor.
    pub fn sync_launch_options(&mut self) {
        self.launch_options = self
            .selected_container_info()
            .map(|container| LaunchOptions {
                runner: container.default_runner.clone(),
                driver: container.default_driver.clone(),
                dxvk: container.default_dxvk.clone(),
                resolution: container.default_resolution.clone().unwrap_or_default(),
                x11: container.default_x11_backend.unwrap_or_default(),
            })
            .unwrap_or_default();
    }

    /// Launch options for a Quick Test run, optionally adding the DXVK HUD.
    fn ad_hoc_options(&self) -> ContainerLaunchOptions {
        let mut options = self.container_launch_options();
        if self.benchmark_hud {
            options
                .extra_env
                .insert("DXVK_HUD".to_string(), "fps,gpuload,devinfo".to_string());
        }
        options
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
        let options = self.container_launch_options();
        let label = format!("container {name}: {target}");

        self.tab = Tab::Logs;
        self.push_log(format!("── container {name}: {target} ──"));
        self.spawn_task(label, move |log| {
            log(&format!("starting {target} for container '{name}'"));
            let result = match tool {
                Some(tool) => {
                    launch_container_tool_with(&paths, &name, tool, &session, &options, log)
                }
                None => launch_container_desktop_with(&paths, &name, &session, &options, log),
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

    /// Remove test containers and test games, then refresh the lists.
    pub fn clean_test_artifacts_now(&mut self) {
        match tdeck_core::clean_test_artifacts(&self.paths) {
            Ok(report) => {
                let message = format!(
                    "cleaned {} test containers, {} test games",
                    report.containers.len(),
                    report.games.len()
                );
                self.status = message.clone();
                self.push_log(message);
            }
            Err(err) => {
                let message = format!("clean failed: {err}");
                self.status = message.clone();
                self.push_log(message);
            }
        }
        self.reload_games();
        self.refresh_components();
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
        self.reload_hub_catalog(true);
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
        let name = source.name.clone();
        if source_is_catalog(&source) {
            let entries = if self.hub_catalog_source.as_deref() == Some(name.as_str()) {
                self.hub_catalog.clone()
            } else {
                match fetch_source_catalog_cached(&self.paths, &source, force_refresh) {
                    Ok(entries) => {
                        self.hub_catalog = entries.clone();
                        self.hub_catalog_source = Some(name.clone());
                        entries
                    }
                    Err(err) => {
                        let message = err.to_string();
                        self.hub_catalog.clear();
                        self.hub_catalog_source = None;
                        self.version_picker = Some(VersionPicker {
                            source,
                            versions: Vec::new(),
                            selected: 0,
                            loading: false,
                            error: Some(message.clone()),
                        });
                        self.status = "release lookup failed — see Logs".to_string();
                        self.push_log(format!("release lookup failed: {message}"));
                        return;
                    }
                }
            };
            let filtered = filter_catalog(&entries, self.hub_category, &self.hub_search);
            let versions = catalog_entries_to_releases(&filtered);
            let count = versions.len();
            self.version_picker = Some(VersionPicker {
                source,
                versions,
                selected: 0,
                loading: false,
                error: None,
            });
            let message = if count == 0 {
                format!("no releases for {name}")
            } else {
                format!("{count} releases for {name}")
            };
            self.status = message.clone();
            self.push_log(format!("hub: {message}"));
            return;
        }
        let paths = self.paths.clone();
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

        // The Hub tab owns the progress bar, so stay there while downloading.
        self.tab = Tab::Hub;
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
            Tab::Launch => {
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
            Tab::Containers | Tab::Settings => {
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
                self.status = "tweaks are available on Launch and Containers".to_string();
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
                    validate_resolution(resolution).map_err(|err| format!("Resolution: {err}"))?;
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
                    validate_resolution(resolution).map_err(|err| format!("Resolution: {err}"))?;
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
                target: None,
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
                target: None,
            },
            FormKind::Import => Form {
                kind,
                title: "Import Components".to_string(),
                fields: vec![field("Path", "", "empty = scan /sdcard, ~, $PREFIX")],
                active: 0,
                hint: "Tab next · Enter import · Esc cancel".to_string(),
                error: None,
                target: None,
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
                target: None,
            },
            FormKind::AdHocExe => {
                let Some(container) = self.selected_container() else {
                    self.status = "no container selected".to_string();
                    return;
                };
                Form {
                    kind,
                    title: format!("Run .exe in {}", container.name),
                    fields: vec![field(
                        "Executable",
                        &self.ad_hoc_exe,
                        "/sdcard/Download/game.exe",
                    )],
                    active: 0,
                    hint: "Enter run · Esc cancel".to_string(),
                    error: None,
                    target: None,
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
                    target: None,
                }
            }
            FormKind::EditSetting => {
                let Some(row) = self.settings_rows.get(self.settings_index).cloned() else {
                    self.status = "no setting selected".to_string();
                    return;
                };
                Form {
                    kind,
                    title: format!("Edit {}", row.label),
                    fields: vec![field("Value", &row.value, &row.help)],
                    active: 0,
                    hint: "Enter save · Esc cancel".to_string(),
                    error: None,
                    target: Some(FormTarget::Setting(self.settings_index)),
                }
            }
            FormKind::EnvEntry => {
                let game_target = self.settings_target_game();
                Form {
                    kind,
                    title: "Environment override".to_string(),
                    fields: vec![field("Key", "", "KEY"), field("Value", "", "value")],
                    active: 0,
                    hint: "Tab next · Enter save · Esc cancel".to_string(),
                    error: None,
                    target: Some(if game_target {
                        FormTarget::GameEnv(None)
                    } else {
                        FormTarget::ContainerEnv(None)
                    }),
                }
            }
            FormKind::CloneContainer => Form {
                kind,
                title: "Clone Container".to_string(),
                fields: vec![field("Target", "", "new container name")],
                active: 0,
                hint: "Enter clone · Esc cancel".to_string(),
                error: None,
                target: None,
            },
            FormKind::DriveMap => Form {
                kind,
                title: "Add Drive Map".to_string(),
                fields: vec![
                    field("Letter", "D", "single drive letter"),
                    field("Path", "", "/absolute/host/path"),
                ],
                active: 0,
                hint: "Tab next · Enter add · Esc cancel".to_string(),
                error: None,
                target: None,
            },
            FormKind::DllOverride => Form {
                kind,
                title: "Add DLL Override".to_string(),
                fields: vec![
                    field("DLL", "d3d11", "dll name without extension"),
                    field("Mode", "n,b", "n, b, d or comma list"),
                ],
                active: 0,
                hint: "Tab next · Enter add · Esc cancel".to_string(),
                error: None,
                target: None,
            },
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
            FormKind::EditSetting => self.submit_setting_form(form),
            FormKind::EnvEntry => self.submit_env_form(form),
            FormKind::CloneContainer => self.submit_clone_container(form),
            FormKind::DriveMap => self.submit_drive_map(form),
            FormKind::DllOverride => self.submit_dll_override(form),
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
        self.push_log(format!("saved profile {}", display_path(&path)));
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
        self.ad_hoc_exe = exe.clone();
        if !self.run_ad_hoc() {
            self.fail_form(form, self.status.clone());
        }
    }

    /// Run [`App::ad_hoc_exe`] in the selected container on a worker thread.
    pub fn run_ad_hoc(&mut self) -> bool {
        if self.task_busy() || self.launching {
            let message = "a background task is already running".to_string();
            self.status = message.clone();
            self.ad_hoc_status = Some(message);
            return false;
        }
        let exe = self.ad_hoc_exe.trim().to_string();
        if exe.is_empty() {
            let message = "enter an .exe path".to_string();
            self.status = message.clone();
            self.ad_hoc_status = Some(message);
            return false;
        }
        let Some(container) = self
            .selected_container()
            .map(|container| container.name.clone())
        else {
            let message = "no container selected".to_string();
            self.status = message.clone();
            self.ad_hoc_status = Some(message);
            return false;
        };
        let paths = self.paths.clone();
        let session = self.session.clone();
        let exe_path = PathBuf::from(&exe);
        let options = self.ad_hoc_options();
        let label = format!("ad-hoc {exe}");
        let message = format!("running {exe} in '{container}'");
        self.status = message.clone();
        self.ad_hoc_status = Some(message.clone());
        self.tab = Tab::Logs;
        self.push_log(format!("── ad-hoc {exe} in {container} ──"));
        self.spawn_task(label, move |log| {
            run_ad_hoc_exe_with(
                &paths,
                &container,
                Path::new(&exe_path),
                &session,
                &options,
                log,
            )
            .map(|status| format!("ad-hoc exited with {status}"))
            .map_err(|err| err.to_string())
        });
        true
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
        self.push_log(format!("saved profile {}", display_path(&path)));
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
        self.poll_doctor();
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
        self.reload_hub_catalog(false);
        self.rebuild_settings();
    }

    fn reload_games(&mut self) {
        let (games, errors) = load_games_report(&self.paths.games_dir());
        self.games = games;
        self.errors = errors
            .iter()
            .map(|(path, err)| format!("{}: {err}", display_path(path)))
            .collect();
        self.runners = scan_all_runner_info(&self.paths);
        self.containers = scan_containers(&self.paths, &self.games);
        self.dxvk = scan_dxvk(&self.paths.dxvk_dir());
        self.refresh_container_statuses();
        self.clamp_selection();
        self.rebuild_settings();
    }

    pub fn log(&mut self, line: impl Into<String>) {
        self.push_log(line.into());
    }

    fn push_log(&mut self, line: String) {
        self.log.push(shorten_home(&line));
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

    // ── cockpit: mode, filtering and navigation ─────────────────────────────

    pub fn mode(&self) -> Mode {
        if self.task_busy() || self.launching {
            Mode::Busy
        } else if self.modal.is_some()
            || self.tweaks_editor.is_some()
            || self.version_picker.is_some()
            || self.search_focus.is_some()
        {
            Mode::Edit
        } else {
            Mode::Normal
        }
    }

    /// Settings rows target the selected game on Launch, the container elsewhere.
    pub fn settings_target_game(&self) -> bool {
        self.tab == Tab::Launch && self.selected_game().is_some()
    }

    fn settings_game(&self) -> Option<&GameConfig> {
        if self.tab == Tab::Launch {
            self.selected_game()
        } else {
            None
        }
    }

    /// Container owning the current settings target.
    fn target_container_info(&self) -> Option<&tdeck_core::ContainerInfo> {
        if let Some(game) = self.settings_game() {
            self.containers
                .iter()
                .find(|container| container.name == game.container)
        } else {
            self.selected_container()
        }
    }

    fn target_container_name(&self) -> Option<String> {
        if let Some(game) = self.settings_game() {
            Some(game.container.clone())
        } else {
            self.selected_container()
                .map(|container| container.name.clone())
        }
    }

    pub fn filtered_games(&self) -> Vec<usize> {
        let query = self.game_search.trim().to_ascii_lowercase();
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
                    || container
                        .arch
                        .as_str()
                        .to_ascii_lowercase()
                        .contains(&query)
                    || container
                        .default_driver
                        .as_deref()
                        .map(|driver| driver.to_ascii_lowercase().contains(&query))
                        .unwrap_or(false)
            })
            .map(|(index, _)| index)
            .collect()
    }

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
                    || driver.kind.as_str().to_ascii_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub fn nav_next(&mut self) {
        match self.focus {
            Pane::Sidebar => self.next_tab(),
            Pane::Workspace | Pane::Inspector => match self.tab {
                Tab::Launch => {
                    self.selected = step_in_filtered(self.selected, &self.filtered_games(), true)
                }
                Tab::Containers => {
                    self.selected_container = step_in_filtered(
                        self.selected_container,
                        &self.filtered_containers(),
                        true,
                    );
                    self.sync_launch_options();
                    self.rebuild_settings();
                }
                Tab::Drivers => {
                    self.selected_driver =
                        step_in_filtered(self.selected_driver, &self.filtered_drivers(), true)
                }
                Tab::Settings => self.setting_next(),
                Tab::Hub => self.select_hub_next(),
                Tab::Logs => self.scroll_log(-1),
            },
        }
    }

    pub fn nav_previous(&mut self) {
        match self.focus {
            Pane::Sidebar => self.previous_tab(),
            Pane::Workspace | Pane::Inspector => match self.tab {
                Tab::Launch => {
                    self.selected = step_in_filtered(self.selected, &self.filtered_games(), false)
                }
                Tab::Containers => {
                    self.selected_container = step_in_filtered(
                        self.selected_container,
                        &self.filtered_containers(),
                        false,
                    );
                    self.sync_launch_options();
                    self.rebuild_settings();
                }
                Tab::Drivers => {
                    self.selected_driver =
                        step_in_filtered(self.selected_driver, &self.filtered_drivers(), false)
                }
                Tab::Settings => self.setting_previous(),
                Tab::Hub => self.select_hub_previous(),
                Tab::Logs => self.scroll_log(1),
            },
        }
    }

    // ── cockpit: log, telemetry and doctor ──────────────────────────────────

    pub fn filtered_log(&self) -> Vec<&str> {
        self.log
            .iter()
            .filter(|line| self.log_filter.matches(line.as_str()))
            .map(String::as_str)
            .collect()
    }

    pub fn log_filter_next(&mut self) {
        self.log_filter = step_filter(self.log_filter, true);
        self.log_scroll = 0;
    }

    pub fn log_filter_previous(&mut self) {
        self.log_filter = step_filter(self.log_filter, false);
        self.log_scroll = 0;
    }

    /// `delta > 0` scrolls toward older lines, `delta < 0` toward the tail.
    pub fn scroll_log(&mut self, delta: isize) {
        let max = self.filtered_log().len().saturating_sub(1);
        let next = self.log_scroll as isize + delta;
        self.log_scroll = next.clamp(0, max as isize) as usize;
    }

    pub fn clear_log(&mut self) {
        self.log.clear();
        self.log_scroll = 0;
    }

    pub fn refresh_telemetry(&mut self) {
        self.telemetry = Some(tdeck_core::collect_telemetry());
        self.last_telemetry = Instant::now();
    }

    /// Called once per UI loop; refreshes telemetry at most once a second.
    pub fn poll_telemetry_tick(&mut self) {
        if self.telemetry.is_none() || self.last_telemetry.elapsed() >= Duration::from_secs(1) {
            self.refresh_telemetry();
        }
    }

    pub fn run_doctor(&mut self) {
        if self.doctor_rx.is_some() {
            self.status = "doctor is already running".to_string();
            return;
        }
        let paths = self.paths.clone();
        let (tx, rx) = mpsc::channel();
        self.doctor_rx = Some(rx);
        self.status = "running doctor…".to_string();
        self.push_log("── doctor ──".to_string());
        std::thread::spawn(move || {
            let mut lines = vec![format!("TermuxDeck {}", tdeck_core::VERSION)];
            for (label, value) in tdeck_core::system_deps::report_lines() {
                lines.push(format!("{label}: {value}"));
            }
            let drivers = scan_drivers(&paths.drivers_dir());
            lines.push(format!("drivers: {} installed", drivers.len()));
            for driver in &drivers {
                lines.push(format!("  {} ({})", driver.name, driver.kind.as_str()));
            }
            let containers = scan_containers(&paths, &[]);
            lines.push(format!("containers: {}", containers.len()));
            for container in &containers {
                lines.push(format!(
                    "  {} ({})",
                    container.name,
                    container.arch.as_str()
                ));
            }
            let _ = tx.send(lines);
        });
    }

    fn poll_doctor(&mut self) {
        let mut received = None;
        let mut disconnected = false;
        if let Some(rx) = self.doctor_rx.as_ref() {
            match rx.try_recv() {
                Ok(lines) => received = Some(lines),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => disconnected = true,
            }
        }
        if let Some(lines) = received {
            self.doctor_rx = None;
            let count = lines.len();
            for line in &lines {
                self.push_log(format!("doctor: {line}"));
            }
            self.doctor_lines = lines;
            self.status = format!("doctor finished ({count} lines)");
        } else if disconnected {
            self.doctor_rx = None;
            self.status = "doctor worker stopped unexpectedly".to_string();
            self.push_log("doctor worker stopped unexpectedly".to_string());
        }
    }

    pub fn launch_target(&self) -> String {
        let game = if self.tab == Tab::Launch {
            self.selected_game()
        } else {
            None
        };
        if let Some(game) = game {
            return format!(
                "{} · {} · {}",
                game.container,
                game.driver,
                game.dxvk.as_deref().unwrap_or("no dxvk")
            );
        }
        let container = self.selected_container_info();
        let name = container
            .map(|container| container.name.clone())
            .unwrap_or_else(|| "no container".to_string());
        let driver = container
            .and_then(|container| container.default_driver.clone())
            .unwrap_or_else(|| "system".to_string());
        let dxvk = container
            .and_then(|container| container.default_dxvk.clone())
            .unwrap_or_else(|| "no dxvk".to_string());
        format!("{name} · {driver} · {dxvk}")
    }

    // ── cockpit: settings model ─────────────────────────────────────────────

    fn active_tweaks(&self) -> Tweaks {
        if let Some(game) = self.settings_game() {
            return game.tweaks.clone();
        }
        self.target_container_info()
            .map(|container| {
                container.default_tweaks.clone().unwrap_or_else(|| {
                    Tweaks::preset(container.default_perf_preset.unwrap_or_default())
                })
            })
            .unwrap_or_default()
    }

    fn active_env(&self) -> BTreeMap<String, String> {
        if let Some(game) = self.settings_game() {
            return game.env.clone();
        }
        self.target_container_info()
            .map(|container| container.default_env.clone())
            .unwrap_or_default()
    }

    fn active_resolution(&self) -> String {
        if let Some(game) = self.settings_game() {
            return game.resolution.clone();
        }
        self.target_container_info()
            .and_then(|container| container.default_resolution.clone())
            .unwrap_or_else(|| "1280x720".to_string())
    }

    fn active_x11(&self) -> X11Backend {
        if let Some(game) = self.settings_game() {
            return game.x11_backend.unwrap_or_default();
        }
        self.target_container_info()
            .and_then(|container| container.default_x11_backend)
            .unwrap_or_default()
    }

    pub fn rebuild_settings(&mut self) {
        let game = self.settings_game().cloned();
        let selected_game = self.selected_game().cloned();
        let target_container = self.target_container_info().cloned();
        let tweaks = self.active_tweaks();
        let active_env = self.active_env();
        self.libgl_dri3_disable = env_flag(&active_env, "LIBGL_DRI3_DISABLE");

        let target_name = game
            .as_ref()
            .map(|game| game.container.clone())
            .or_else(|| {
                target_container
                    .as_ref()
                    .map(|container| container.name.clone())
            })
            .unwrap_or_else(|| "default".to_string());
        let driver = game
            .as_ref()
            .map(|game| game.driver.clone())
            .or_else(|| {
                target_container
                    .as_ref()
                    .and_then(|c| c.default_driver.clone())
            })
            .unwrap_or_else(|| "system".to_string());
        let runner = game
            .as_ref()
            .map(|game| normalize_runner_name(&game.runner))
            .or_else(|| {
                target_container
                    .as_ref()
                    .and_then(|c| c.default_runner.clone())
            })
            .unwrap_or_else(|| "system".to_string());
        let dxvk = game
            .as_ref()
            .map(|game| game.dxvk.clone().unwrap_or_else(|| "none".to_string()))
            .or_else(|| {
                target_container
                    .as_ref()
                    .and_then(|c| c.default_dxvk.clone())
            })
            .unwrap_or_else(|| "none".to_string());
        let container_default_env = target_container
            .as_ref()
            .map(|container| container.default_env.clone())
            .unwrap_or_default();
        let vkd3d = container_default_env
            .get("TDECK_VKD3D")
            .cloned()
            .unwrap_or_else(|| "none".to_string());
        let translator = container_default_env
            .get("TDECK_TRANSLATOR")
            .cloned()
            .unwrap_or_else(|| "none".to_string());
        let resolution = self.active_resolution();
        let x11 = self.active_x11();
        let services = target_container
            .as_ref()
            .and_then(|container| container.services_mode.clone())
            .map(|mode| {
                if mode.eq_ignore_ascii_case("essential") {
                    "Essential".to_string()
                } else {
                    "Full".to_string()
                }
            })
            .unwrap_or_else(|| "Full".to_string());
        let windows_version = target_container
            .as_ref()
            .and_then(|container| container.windows_version.clone())
            .unwrap_or_else(|| WINDOWS_VERSIONS[0].to_string());

        let mut rows: Vec<SettingRow> = Vec::new();
        let mut push = |section: &'static str,
                        label: String,
                        value: String,
                        kind: SettingKind,
                        help: String| {
            rows.push(SettingRow {
                section,
                label,
                value,
                kind,
                help,
            });
        };

        push(
            SECTION_CONTAINER,
            "Container".to_string(),
            target_name.clone(),
            SettingKind::Choice,
            "Wine prefix used for this target".to_string(),
        );
        push(
            SECTION_CONTAINER,
            "Driver".to_string(),
            driver,
            SettingKind::Choice,
            "isolated Vulkan driver".to_string(),
        );
        push(
            SECTION_CONTAINER,
            "Runner".to_string(),
            runner,
            SettingKind::Choice,
            "Wine runner; system uses the host runtime".to_string(),
        );
        push(
            SECTION_CONTAINER,
            "DXVK".to_string(),
            dxvk,
            SettingKind::Choice,
            "DXVK build; none disables managed DXVK".to_string(),
        );
        push(
            SECTION_CONTAINER,
            "VKD3D".to_string(),
            vkd3d,
            SettingKind::Choice,
            "VKD3D-Proton d3d12 injection component; none disables it".to_string(),
        );
        push(
            SECTION_CONTAINER,
            "Translator".to_string(),
            translator,
            SettingKind::Choice,
            "x86 translator: WOWBox64 · FEXCore or a component under translators/"
                .to_string(),
        );
        push(
            SECTION_CONTAINER,
            "Resolution".to_string(),
            resolution.clone(),
            SettingKind::Choice,
            "virtual desktop WIDTHxHEIGHT".to_string(),
        );
        push(
            SECTION_CONTAINER,
            "X11 backend".to_string(),
            x11.label().to_string(),
            SettingKind::Choice,
            "external Termux:X11 client".to_string(),
        );
        push(
            SECTION_CONTAINER,
            "Services".to_string(),
            services,
            SettingKind::Choice,
            "Windows services retained while launching".to_string(),
        );
        push(
            SECTION_CONTAINER,
            "Windows version".to_string(),
            windows_version,
            SettingKind::Choice,
            "reported Windows version".to_string(),
        );
        push(
            SECTION_CONTAINER,
            "Perf preset".to_string(),
            tweaks.perf_preset.label().to_string(),
            SettingKind::Choice,
            "Box64/Wine performance profile".to_string(),
        );
        push(
            SECTION_CONTAINER,
            "Save launch defaults".to_string(),
            "run".to_string(),
            SettingKind::Action,
            "persist the launch options to the container".to_string(),
        );
        push(
            SECTION_CONTAINER,
            "Clone container".to_string(),
            "run".to_string(),
            SettingKind::Action,
            "copy this prefix into a new container".to_string(),
        );
        if let Some(container) = &target_container {
            for map in &container.drive_maps {
                push(
                    SECTION_CONTAINER,
                    format!("Drive {}:", map.letter.to_ascii_uppercase()),
                    map.target.clone(),
                    SettingKind::Text,
                    "extra DOS drive; Enter edits, Delete removes".to_string(),
                );
            }
        }
        push(
            SECTION_CONTAINER,
            "Add drive map".to_string(),
            "run".to_string(),
            SettingKind::Action,
            "map another host directory into the prefix".to_string(),
        );

        let graphics = &tweaks.graphics;
        for item in DXVK_HUD_ITEMS {
            push(
                SECTION_ENGINE,
                format!("HUD {item}"),
                toggle_value(graphics.dxvk_hud.iter().any(|value| value == item)),
                SettingKind::Toggle,
                format!("DXVK_HUD {item}"),
            );
        }
        push(
            SECTION_ENGINE,
            "DXVK_ASYNC".to_string(),
            toggle_value(graphics.dxvk_async),
            SettingKind::Toggle,
            "DXVK_ASYNC".to_string(),
        );
        push(
            SECTION_ENGINE,
            "DXVK_STATE_CACHE".to_string(),
            toggle_value(graphics.dxvk_state_cache),
            SettingKind::Toggle,
            "DXVK_STATE_CACHE".to_string(),
        );
        push(
            SECTION_ENGINE,
            "Frame limit".to_string(),
            graphics.dxvk_frame_rate.to_string(),
            SettingKind::Number,
            "DXVK_FRAME_RATE; 0 = unlimited".to_string(),
        );
        for option in VKD3D_OPTIONS {
            push(
                SECTION_ENGINE,
                format!("VKD3D {option}"),
                toggle_value(graphics.vkd3d_config.iter().any(|value| value == option)),
                SettingKind::Toggle,
                format!("VKD3D_CONFIG {option}"),
            );
        }
        push(
            SECTION_ENGINE,
            "MESA_NO_ERROR".to_string(),
            toggle_value(graphics.mesa_no_error),
            SettingKind::Toggle,
            "MESA_NO_ERROR".to_string(),
        );
        for flag in TU_DEBUG_FLAGS {
            push(
                SECTION_ENGINE,
                format!("TU_DEBUG {flag}"),
                toggle_value(graphics.tu_debug.iter().any(|value| value == flag)),
                SettingKind::Toggle,
                format!("TU_DEBUG {flag}"),
            );
        }
        push(
            SECTION_ENGINE,
            "WSI present".to_string(),
            graphics.wsi_present_mode.clone(),
            SettingKind::Choice,
            "MESA_VK_WSI_PRESENT_MODE".to_string(),
        );
        push(
            SECTION_ENGINE,
            "GL version".to_string(),
            display_or_default(&graphics.gl_version_override, "untouched"),
            SettingKind::Choice,
            "MESA_GL_VERSION_OVERRIDE".to_string(),
        );
        push(
            SECTION_ENGINE,
            "GLSL version".to_string(),
            display_or_default(&graphics.glsl_version_override, "untouched"),
            SettingKind::Choice,
            "MESA_GLSL_VERSION_OVERRIDE".to_string(),
        );
        push(
            SECTION_ENGINE,
            "DPI".to_string(),
            graphics.dpi.to_string(),
            SettingKind::Number,
            "WINE_DPI (96..240)".to_string(),
        );
        push(
            SECTION_ENGINE,
            "Offscreen".to_string(),
            graphics.offscreen_mode.clone(),
            SettingKind::Choice,
            "WINE_OFFSCREEN_MODE".to_string(),
        );
        push(
            SECTION_ENGINE,
            "Video memory".to_string(),
            graphics.video_memory_mb.to_string(),
            SettingKind::Number,
            "WINE_VIDEO_MEMORY_MB (512..8192)".to_string(),
        );
        push(
            SECTION_ENGINE,
            "Mouse warp".to_string(),
            graphics.mouse_warp.clone(),
            SettingKind::Choice,
            "WINE_MOUSE_WARP".to_string(),
        );
        push(
            SECTION_ENGINE,
            "LIBGL_DRI3_DISABLE".to_string(),
            toggle_value(self.libgl_dri3_disable),
            SettingKind::Toggle,
            "LIBGL_DRI3_DISABLE=1 in the environment".to_string(),
        );
        for dll in &tweaks.dll_overrides {
            push(
                SECTION_ENGINE,
                format!("DLL {}", dll.dll),
                dll.mode.clone(),
                SettingKind::Text,
                "WINEDLLOVERRIDES; Delete removes".to_string(),
            );
        }
        push(
            SECTION_ENGINE,
            "Add DLL override".to_string(),
            "run".to_string(),
            SettingKind::Action,
            "add a WINEDLLOVERRIDES entry".to_string(),
        );

        let box64 = &tweaks.box64;
        let wine = &tweaks.wine;
        push(
            SECTION_BOX64,
            "Perf preset".to_string(),
            tweaks.perf_preset.label().to_string(),
            SettingKind::Choice,
            "performance preset".to_string(),
        );
        for (label, value, max) in [
            ("BIGBLOCK", box64.bigblock, 3),
            ("STRONGMEM", box64.strongmem, 3),
            ("SAFEFLAGS", box64.safeflags, 2),
            ("LOG", box64.log, 3),
        ] {
            push(
                SECTION_BOX64,
                label.to_string(),
                value.to_string(),
                SettingKind::Number,
                format!("BOX64_DYNAREC_{label} (0..={max})"),
            );
        }
        for (label, on) in [
            ("FASTNAN", box64.fastnan),
            ("FASTROUND", box64.fastround),
            ("X87DOUBLE", box64.x87double),
            ("WAIT", box64.wait),
            ("CALLRET", box64.callret),
            ("ALIGNED_ATOMICS", box64.aligned_atomics),
            ("NOBANNER", box64.nobanner),
            ("SHOWSEGV", box64.showsegv),
            ("ESYNC", wine.esync),
            ("FSYNC", wine.fsync),
            ("LARGE_ADDRESS_AWARE", wine.large_address_aware),
            ("STAGING_SHARED_MEMORY", wine.staging_shared_memory),
        ] {
            push(
                SECTION_BOX64,
                label.to_string(),
                toggle_value(on),
                SettingKind::Toggle,
                format!("{label} environment toggle"),
            );
        }
        push(
            SECTION_BOX64,
            "CPU topology".to_string(),
            wine.cpu_topology.clone(),
            SettingKind::Text,
            "WINE_CPU_TOPOLOGY, e.g. 4:4,5,6,7".to_string(),
        );
        push(
            SECTION_BOX64,
            "Audio backend".to_string(),
            wine.audio_backend.clone(),
            SettingKind::Choice,
            "WINE_AUDIO_DRIVER".to_string(),
        );
        push(
            SECTION_BOX64,
            "Pulse latency".to_string(),
            wine.pulse_latency_ms.to_string(),
            SettingKind::Number,
            "PULSE_LATENCY_MSEC (30..150)".to_string(),
        );

        let container_env = target_container
            .as_ref()
            .map(|container| container.default_env.clone())
            .unwrap_or_default();
        let autostart = env_flag(&container_env, "TDECK_X11_AUTOSTART");
        push(
            SECTION_X11,
            "X11 auto-start".to_string(),
            toggle_value(autostart),
            SettingKind::Toggle,
            "persist TDECK_X11_AUTOSTART=1 in container env".to_string(),
        );
        let mode = resolution_mode(&resolution);
        push(
            SECTION_X11,
            "Resolution mode".to_string(),
            mode.to_string(),
            SettingKind::Choice,
            format!("container resolution: {resolution}"),
        );

        for (key, value) in &container_env {
            push(
                SECTION_ENV,
                format!("Container ENV {key}"),
                value.clone(),
                SettingKind::Text,
                format!("{key}={value}"),
            );
        }
        push(
            SECTION_ENV,
            "Add environment override".to_string(),
            "run".to_string(),
            SettingKind::Action,
            "add a KEY=value to container defaults".to_string(),
        );
        let game_env = selected_game
            .as_ref()
            .map(|game| game.env.clone())
            .unwrap_or_default();
        for (key, value) in &game_env {
            push(
                SECTION_ENV,
                format!("Game ENV {key}"),
                value.clone(),
                SettingKind::Text,
                format!("{key}={value}"),
            );
        }
        if selected_game.is_some() {
            push(
                SECTION_ENV,
                "Add game environment override".to_string(),
                "run".to_string(),
                SettingKind::Action,
                "add a KEY=value to the selected game".to_string(),
            );
        }

        for (label, help) in [
            ("Run doctor", "check system dependencies and components"),
            ("Kill all Wine", "stop every Wine process in this deck"),
            (
                "Kill selected container",
                "stop the highlighted container only",
            ),
            (
                "Clean test artifacts",
                "remove test containers and test games",
            ),
            ("Import component", "scan or import a driver/runner/DXVK"),
            ("Open hub", "switch to the Remote Hub tab"),
        ] {
            push(
                SECTION_SYSTEM,
                label.to_string(),
                "run".to_string(),
                SettingKind::Action,
                help.to_string(),
            );
        }

        self.settings_rows = rows;
        if self.settings_index >= self.settings_rows.len() {
            self.settings_index = self.settings_rows.len().saturating_sub(1);
        }
        self.ensure_settings_visible();
    }

    fn ensure_settings_visible(&mut self) {
        if self.settings_index < self.settings_scroll {
            self.settings_scroll = self.settings_index;
        } else if self.settings_index >= self.settings_scroll + SETTINGS_WINDOW {
            self.settings_scroll = self.settings_index + 1 - SETTINGS_WINDOW;
        }
    }

    pub fn setting_next(&mut self) {
        if self.settings_rows.is_empty() {
            return;
        }
        self.settings_index = (self.settings_index + 1).min(self.settings_rows.len() - 1);
        self.ensure_settings_visible();
    }

    pub fn setting_previous(&mut self) {
        self.settings_index = self.settings_index.saturating_sub(1);
        self.ensure_settings_visible();
    }

    pub fn activate_setting(&mut self) {
        let Some(row) = self.settings_rows.get(self.settings_index).cloned() else {
            return;
        };
        match row.kind {
            SettingKind::Toggle => {
                let value = if row.value == "on" { "off" } else { "on" };
                self.apply_setting_value(row.section, &row.label, value.to_string());
            }
            SettingKind::Choice | SettingKind::Number => self.cycle_setting(1),
            SettingKind::Text => self.edit_setting(),
            SettingKind::Action => self.run_setting_action(&row),
        }
    }

    pub fn cycle_setting(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let Some(row) = self.settings_rows.get(self.settings_index).cloned() else {
            return;
        };
        match row.kind {
            SettingKind::Toggle => {
                let value = if row.value == "on" { "off" } else { "on" };
                self.apply_setting_value(row.section, &row.label, value.to_string());
            }
            SettingKind::Choice => {
                let choices = self.setting_choices(row.section, &row.label);
                if choices.is_empty() {
                    return;
                }
                let current = if row.value == "untouched" {
                    String::new()
                } else {
                    row.value.clone()
                };
                let next = step(&choices, &current, delta > 0);
                self.apply_setting_value(row.section, &row.label, next);
            }
            SettingKind::Number => {
                let Some((min, max, step_by)) = self.setting_number(row.section, &row.label) else {
                    return;
                };
                let current = row.value.trim().parse::<i64>().unwrap_or(min as i64);
                let next = (current + i64::from(delta) * i64::from(step_by))
                    .clamp(i64::from(min), i64::from(max));
                self.apply_setting_value(row.section, &row.label, next.to_string());
            }
            SettingKind::Text | SettingKind::Action => {}
        }
    }

    fn setting_choices(&self, section: &str, label: &str) -> Vec<String> {
        match (section, label) {
            (SECTION_CONTAINER, "Container") => self
                .containers
                .iter()
                .map(|container| container.name.clone())
                .collect(),
            (SECTION_CONTAINER, "Driver") => self.container_driver_choices(),
            (SECTION_CONTAINER, "Runner") => self.container_runner_choices(),
            (SECTION_CONTAINER, "DXVK") => self.dxvk_choices(),
            (SECTION_CONTAINER, "VKD3D") => {
                let mut choices = vec!["none".to_string()];
                choices.extend(component_dirs(&tdeck_core::archive::vkd3d_dir(&self.paths)));
                choices
            }
            (SECTION_CONTAINER, "Translator") => {
                let mut choices = vec![
                    "none".to_string(),
                    "wowbox64".to_string(),
                    "fexcore".to_string(),
                ];
                for name in component_dirs(&tdeck_core::archive::translators_dir(&self.paths)) {
                    if !choices.iter().any(|choice| choice == &name) {
                        choices.push(name);
                    }
                }
                choices
            }
            (SECTION_CONTAINER, "Resolution") => RESOLUTIONS
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            (SECTION_CONTAINER, "X11 backend") => X11Backend::ALL
                .iter()
                .map(|backend| backend.label().to_string())
                .collect(),
            (SECTION_CONTAINER, "Services") => vec!["Full".to_string(), "Essential".to_string()],
            (SECTION_CONTAINER, "Windows version") => WINDOWS_VERSIONS
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            (SECTION_CONTAINER, "Perf preset") | (SECTION_BOX64, "Perf preset") => ENGINE_PRESETS
                .iter()
                .map(|preset| preset.label().to_string())
                .collect(),
            (SECTION_ENGINE, "WSI present") => PRESENT_MODES
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            (SECTION_ENGINE, "GL version") => GL_VERSION_OVERRIDES
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            (SECTION_ENGINE, "GLSL version") => GLSL_VERSION_OVERRIDES
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            (SECTION_ENGINE, "Offscreen") => OFFSCREEN_MODES
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            (SECTION_ENGINE, "Mouse warp") => MOUSE_WARP_MODES
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            (SECTION_BOX64, "Audio backend") => AUDIO_BACKENDS
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            (SECTION_X11, "Resolution mode") => {
                vec![
                    "album".to_string(),
                    "landscape".to_string(),
                    "portrait".to_string(),
                ]
            }
            _ => Vec::new(),
        }
    }

    fn setting_number(&self, section: &str, label: &str) -> Option<(u32, u32, u32)> {
        match (section, label) {
            (SECTION_ENGINE, "Frame limit") => Some((0, 144, 1)),
            (SECTION_ENGINE, "DPI") => Some((96, 240, 4)),
            (SECTION_ENGINE, "Video memory") => Some((512, 8192, 256)),
            (SECTION_BOX64, "BIGBLOCK") | (SECTION_BOX64, "STRONGMEM") => Some((0, 3, 1)),
            (SECTION_BOX64, "SAFEFLAGS") => Some((0, 2, 1)),
            (SECTION_BOX64, "LOG") => Some((0, 3, 1)),
            (SECTION_BOX64, "Pulse latency") => Some((30, 150, 5)),
            _ => None,
        }
    }

    pub fn edit_setting(&mut self) {
        let Some(row) = self.settings_rows.get(self.settings_index).cloned() else {
            return;
        };
        if row.kind != SettingKind::Text {
            self.activate_setting();
            return;
        }
        if row.section == SECTION_ENV {
            let (key, target) = if let Some(key) = row.label.strip_prefix("Container ENV ") {
                (
                    key.to_string(),
                    FormTarget::ContainerEnv(Some(key.to_string())),
                )
            } else if let Some(key) = row.label.strip_prefix("Game ENV ") {
                (key.to_string(), FormTarget::GameEnv(Some(key.to_string())))
            } else {
                (String::new(), FormTarget::ContainerEnv(None))
            };
            let value = row.value.clone();
            let title = if key.is_empty() {
                "Environment override".to_string()
            } else {
                format!("Edit {key}")
            };
            self.modal = Some(Form {
                kind: FormKind::EnvEntry,
                title,
                fields: vec![field("Key", &key, "KEY"), field("Value", &value, "value")],
                active: if key.is_empty() { 0 } else { 1 },
                hint: "Tab next · Enter save · Esc cancel".to_string(),
                error: None,
                target: Some(target),
            });
            return;
        }
        self.open_modal(FormKind::EditSetting);
    }

    fn run_setting_action(&mut self, row: &SettingRow) {
        match row.label.as_str() {
            "Save launch defaults" => self.save_launch_defaults(),
            "Clone container" => self.open_modal(FormKind::CloneContainer),
            "Add drive map" => self.open_modal(FormKind::DriveMap),
            "Add DLL override" => self.open_modal(FormKind::DllOverride),
            "Add environment override" => {
                self.modal = Some(Form {
                    kind: FormKind::EnvEntry,
                    title: "Environment override".to_string(),
                    fields: vec![field("Key", "", "KEY"), field("Value", "", "value")],
                    active: 0,
                    hint: "Tab next · Enter save · Esc cancel".to_string(),
                    error: None,
                    target: Some(FormTarget::ContainerEnv(None)),
                });
            }
            "Add game environment override" => {
                self.modal = Some(Form {
                    kind: FormKind::EnvEntry,
                    title: "Game environment".to_string(),
                    fields: vec![field("Key", "", "KEY"), field("Value", "", "value")],
                    active: 0,
                    hint: "Tab next · Enter save · Esc cancel".to_string(),
                    error: None,
                    target: Some(FormTarget::GameEnv(None)),
                });
            }
            "Run doctor" => self.run_doctor(),
            "Kill all Wine" => self.kill_all_wine_now(),
            "Kill selected container" => self.kill_selected_container(),
            "Clean test artifacts" => self.clean_test_artifacts_now(),
            "Import component" => self.open_modal(FormKind::Import),
            "Open hub" => self.set_tab(Tab::Hub),
            _ => {
                self.status = format!("no action for '{}'", row.label);
            }
        }
    }

    /// Remove the highlighted env/drive/DLL row, when it has a removal action.
    pub fn delete_setting_row(&mut self) {
        let Some(row) = self.settings_rows.get(self.settings_index).cloned() else {
            return;
        };
        if row.section == SECTION_ENV {
            if let Some(key) = row.label.strip_prefix("Container ENV ") {
                self.remove_env_value(false, key);
                return;
            }
            if let Some(key) = row.label.strip_prefix("Game ENV ") {
                self.remove_env_value(true, key);
                return;
            }
        }
        if let Some(letter) = row.label.strip_prefix("Drive ") {
            let letter = letter.trim_end_matches(':').to_string();
            if let Some(name) = self.target_container_name() {
                let paths = self.paths.clone();
                let result = remove_drive_map(&paths, &name, &letter);
                self.finish_container_write(
                    result,
                    format!("removed drive {letter}: from '{name}'"),
                );
                return;
            }
        }
        if let Some(dll) = row.label.strip_prefix("DLL ") {
            let mut tweaks = self.active_tweaks();
            let before = tweaks.dll_overrides.len();
            tweaks
                .dll_overrides
                .retain(|entry| !entry.dll.eq_ignore_ascii_case(dll));
            if tweaks.dll_overrides.len() == before {
                self.status = format!("no DLL override named '{dll}'");
                return;
            }
            self.persist_active_tweaks(&tweaks, format!("removed DLL override {dll}"));
            return;
        }
        self.status = "this setting cannot be removed".to_string();
    }

    fn apply_setting_value(&mut self, section: &str, label: &str, value: String) {
        let value = value.trim().to_string();
        let game_target = self.settings_target_game();
        match section {
            SECTION_CONTAINER => self.apply_container_setting(label, &value, game_target),
            SECTION_ENGINE => self.apply_engine_setting(label, &value),
            SECTION_BOX64 => self.apply_box64_setting(label, &value),
            SECTION_X11 => self.apply_x11_setting(label, &value),
            _ => {}
        }
    }

    fn apply_container_setting(&mut self, label: &str, value: &str, game_target: bool) {
        match label {
            "Container" => {
                if game_target {
                    let value = value.to_string();
                    self.update_selected_game(format!("container → {value}"), move |game| {
                        game.container = value;
                    });
                } else if let Some(index) = self
                    .containers
                    .iter()
                    .position(|container| container.name == value)
                {
                    self.selected_container = index;
                    self.sync_launch_options();
                    self.status = format!("container '{value}' selected");
                    self.rebuild_settings();
                }
            }
            "Driver" => {
                if game_target {
                    let value = value.to_string();
                    self.update_selected_game(format!("driver → {value}"), move |game| {
                        game.driver = value;
                    });
                } else if let Some(name) = self.target_container_name() {
                    let paths = self.paths.clone();
                    let result =
                        set_container_driver(&paths, &name, normalized_optional(value).as_deref());
                    self.finish_container_write(
                        result,
                        format!("container '{name}' driver → {value}"),
                    );
                }
            }
            "Runner" => {
                if game_target {
                    let stored = if value == "system" { "wine" } else { value };
                    let stored = stored.to_string();
                    self.update_selected_game(format!("runner → {value}"), move |game| {
                        game.runner = stored;
                    });
                } else if let Some(name) = self.target_container_name() {
                    let paths = self.paths.clone();
                    let result =
                        set_container_runner(&paths, &name, normalized_optional(value).as_deref());
                    self.finish_container_write(
                        result,
                        format!("container '{name}' runner → {value}"),
                    );
                }
            }
            "DXVK" => {
                if game_target {
                    let stored = (value != "none").then(|| value.to_string());
                    self.update_selected_game(format!("dxvk → {value}"), move |game| {
                        game.dxvk = stored;
                    });
                } else if let Some(name) = self.target_container_name() {
                    let stored = (value != "none").then_some(value);
                    let paths = self.paths.clone();
                    let result = set_container_dxvk(&paths, &name, stored);
                    self.finish_container_write(
                        result,
                        format!("container '{name}' dxvk → {value}"),
                    );
                }
            }
            "VKD3D" => {
                if value == "none" {
                    self.remove_env_value(false, "TDECK_VKD3D");
                } else {
                    self.set_env_value(false, "TDECK_VKD3D", value);
                }
            }
            "Translator" => {
                if value == "none" {
                    self.remove_env_value(false, "TDECK_TRANSLATOR");
                } else {
                    self.set_env_value(false, "TDECK_TRANSLATOR", value);
                }
            }
            "Resolution" => {
                if game_target {
                    let value = value.to_string();
                    if validate_resolution(&value).is_err() {
                        self.status = format!("invalid resolution '{value}'");
                        return;
                    }
                    self.update_selected_game(format!("resolution → {value}"), move |game| {
                        game.resolution = value;
                    });
                } else if let Some(name) = self.target_container_name() {
                    self.set_container_resolution(&name, value);
                }
            }
            "X11 backend" => {
                let backend = X11Backend::ALL
                    .iter()
                    .copied()
                    .find(|backend| backend.label() == value)
                    .unwrap_or_default();
                if game_target {
                    self.update_selected_game(format!("x11 → {}", backend.label()), move |game| {
                        game.x11_backend = Some(backend);
                    });
                } else if let Some(name) = self.target_container_name() {
                    self.set_container_x11(&name, backend);
                }
            }
            "Services" => {
                if let Some(name) = self.target_container_name() {
                    let mode = if value.eq_ignore_ascii_case("essential") {
                        "essential"
                    } else {
                        "full"
                    };
                    let paths = self.paths.clone();
                    let result = set_services_mode(&paths, &name, mode);
                    self.finish_container_write(
                        result,
                        format!("container '{name}' services: {mode}"),
                    );
                }
            }
            "Windows version" => {
                if let Some(name) = self.target_container_name() {
                    let paths = self.paths.clone();
                    let result = set_windows_version(&paths, &name, value);
                    self.finish_container_write(result, format!("container '{name}' → {value}"));
                }
            }
            "Perf preset" => self.apply_perf_preset(value),
            _ => {
                if let Some(letter) = label.strip_prefix("Drive ") {
                    let letter = letter.trim_end_matches(':');
                    if let Some(name) = self.target_container_name() {
                        let paths = self.paths.clone();
                        let result = add_drive_map(&paths, &name, letter, Path::new(value));
                        self.finish_container_write(
                            result,
                            format!("mapped drive {letter}: in '{name}' → {value}"),
                        );
                    }
                }
            }
        }
    }

    fn apply_engine_setting(&mut self, label: &str, value: &str) {
        if let Some(item) = label.strip_prefix("HUD ") {
            let item = item.to_string();
            let on = value == "on";
            self.mutate_tweaks(
                format!("DXVK_HUD {item} {}", if on { "on" } else { "off" }),
                move |tweaks| apply_flag(&mut tweaks.graphics.dxvk_hud, &item, on),
            );
            return;
        }
        if let Some(option) = label.strip_prefix("VKD3D ") {
            let option = option.to_string();
            let on = value == "on";
            self.mutate_tweaks(
                format!("VKD3D_CONFIG {option} {}", if on { "on" } else { "off" }),
                move |tweaks| apply_flag(&mut tweaks.graphics.vkd3d_config, &option, on),
            );
            return;
        }
        if let Some(flag) = label.strip_prefix("TU_DEBUG ") {
            let flag = flag.to_string();
            let on = value == "on";
            self.mutate_tweaks(
                format!("TU_DEBUG {flag} {}", if on { "on" } else { "off" }),
                move |tweaks| apply_flag(&mut tweaks.graphics.tu_debug, &flag, on),
            );
            return;
        }
        if let Some(dll) = label.strip_prefix("DLL ") {
            let dll = dll.to_string();
            let mode = value.to_string();
            let entry = DllOverride {
                dll: dll.clone(),
                mode: mode.clone(),
            };
            if !entry.is_valid() {
                self.status = format!("invalid DLL override '{dll}={mode}'");
                return;
            }
            self.mutate_tweaks(format!("DLL {dll}={mode}"), move |tweaks| {
                if let Some(existing) = tweaks
                    .dll_overrides
                    .iter_mut()
                    .find(|entry| entry.dll.eq_ignore_ascii_case(&dll))
                {
                    existing.mode = mode;
                } else {
                    tweaks.dll_overrides.push(DllOverride { dll, mode });
                }
            });
            return;
        }
        let on = value == "on";
        match label {
            "DXVK_ASYNC" => self.mutate_tweaks(
                format!("DXVK_ASYNC {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.graphics.dxvk_async = on,
            ),
            "DXVK_STATE_CACHE" => self.mutate_tweaks(
                format!("DXVK_STATE_CACHE {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.graphics.dxvk_state_cache = on,
            ),
            "MESA_NO_ERROR" => self.mutate_tweaks(
                format!("MESA_NO_ERROR {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.graphics.mesa_no_error = on,
            ),
            "Frame limit" => {
                let parsed = value.parse::<u32>().unwrap_or(0).min(144);
                self.mutate_tweaks(format!("frame limit → {parsed}"), move |tweaks| {
                    tweaks.graphics.dxvk_frame_rate = parsed
                })
            }
            "DPI" => {
                let parsed = value.parse::<u32>().unwrap_or(96).clamp(96, 240);
                self.mutate_tweaks(format!("DPI → {parsed}"), move |tweaks| {
                    tweaks.graphics.dpi = parsed
                })
            }
            "Video memory" => {
                let parsed = value.parse::<u32>().unwrap_or(512).clamp(512, 8192);
                self.mutate_tweaks(format!("video memory → {parsed} MB"), move |tweaks| {
                    tweaks.graphics.video_memory_mb = parsed
                })
            }
            "WSI present" => {
                let value = value.to_string();
                self.mutate_tweaks(format!("WSI present → {value}"), move |tweaks| {
                    tweaks.graphics.wsi_present_mode = value
                })
            }
            "GL version" => {
                let value = if value == "untouched" { "" } else { value }.to_string();
                self.mutate_tweaks(format!("GL version → {value}"), move |tweaks| {
                    tweaks.graphics.gl_version_override = value
                })
            }
            "GLSL version" => {
                let value = if value == "untouched" { "" } else { value }.to_string();
                self.mutate_tweaks(format!("GLSL version → {value}"), move |tweaks| {
                    tweaks.graphics.glsl_version_override = value
                })
            }
            "Offscreen" => {
                let value = value.to_string();
                self.mutate_tweaks(format!("offscreen → {value}"), move |tweaks| {
                    tweaks.graphics.offscreen_mode = value
                })
            }
            "Mouse warp" => {
                let value = value.to_string();
                self.mutate_tweaks(format!("mouse warp → {value}"), move |tweaks| {
                    tweaks.graphics.mouse_warp = value
                })
            }
            "LIBGL_DRI3_DISABLE" => {
                let on = value == "on";
                let game_target = self.settings_target_game();
                if on {
                    self.set_env_value(game_target, "LIBGL_DRI3_DISABLE", "1");
                } else {
                    self.remove_env_value(game_target, "LIBGL_DRI3_DISABLE");
                }
            }
            _ => {}
        }
    }

    fn apply_box64_setting(&mut self, label: &str, value: &str) {
        let on = value == "on";
        match label {
            "Perf preset" => self.apply_perf_preset(value),
            "BIGBLOCK" | "STRONGMEM" | "SAFEFLAGS" | "LOG" => {
                let max = if label == "SAFEFLAGS" { 2 } else { 3 };
                let parsed = value.parse::<u8>().unwrap_or(0).min(max);
                let label = label.to_string();
                self.mutate_tweaks(format!("{label} → {parsed}"), move |tweaks| {
                    match label.as_str() {
                        "BIGBLOCK" => tweaks.box64.bigblock = parsed,
                        "STRONGMEM" => tweaks.box64.strongmem = parsed,
                        "SAFEFLAGS" => tweaks.box64.safeflags = parsed,
                        _ => tweaks.box64.log = parsed,
                    }
                });
            }
            "FASTNAN" => self.mutate_tweaks(
                format!("FASTNAN {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.box64.fastnan = on,
            ),
            "FASTROUND" => self.mutate_tweaks(
                format!("FASTROUND {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.box64.fastround = on,
            ),
            "X87DOUBLE" => self.mutate_tweaks(
                format!("X87DOUBLE {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.box64.x87double = on,
            ),
            "WAIT" => self.mutate_tweaks(
                format!("WAIT {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.box64.wait = on,
            ),
            "CALLRET" => self.mutate_tweaks(
                format!("CALLRET {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.box64.callret = on,
            ),
            "ALIGNED_ATOMICS" => self.mutate_tweaks(
                format!("ALIGNED_ATOMICS {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.box64.aligned_atomics = on,
            ),
            "NOBANNER" => self.mutate_tweaks(
                format!("NOBANNER {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.box64.nobanner = on,
            ),
            "SHOWSEGV" => self.mutate_tweaks(
                format!("SHOWSEGV {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.box64.showsegv = on,
            ),
            "ESYNC" => self.mutate_tweaks(
                format!("ESYNC {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.wine.esync = on,
            ),
            "FSYNC" => self.mutate_tweaks(
                format!("FSYNC {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.wine.fsync = on,
            ),
            "LARGE_ADDRESS_AWARE" => self.mutate_tweaks(
                format!("LARGE_ADDRESS_AWARE {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.wine.large_address_aware = on,
            ),
            "STAGING_SHARED_MEMORY" => self.mutate_tweaks(
                format!("STAGING_SHARED_MEMORY {}", if on { "on" } else { "off" }),
                move |tweaks| tweaks.wine.staging_shared_memory = on,
            ),
            "CPU topology" => {
                let value = value.to_string();
                self.mutate_tweaks(format!("CPU topology → {value}"), move |tweaks| {
                    tweaks.wine.cpu_topology = value
                })
            }
            "Audio backend" => {
                let value = value.to_string();
                self.mutate_tweaks(format!("audio backend → {value}"), move |tweaks| {
                    tweaks.wine.audio_backend = value
                })
            }
            "Pulse latency" => {
                let parsed = value.parse::<u32>().unwrap_or(30).clamp(30, 150);
                self.mutate_tweaks(format!("pulse latency → {parsed} ms"), move |tweaks| {
                    tweaks.wine.pulse_latency_ms = parsed
                })
            }
            _ => {}
        }
    }

    fn apply_x11_setting(&mut self, label: &str, value: &str) {
        match label {
            "X11 auto-start" => {
                let on = value == "on";
                self.set_env_value(false, "TDECK_X11_AUTOSTART", if on { "1" } else { "0" });
            }
            "Resolution mode" => {
                let resolution = match value {
                    "album" => DEFAULT_ALBUM_RESOLUTION.to_string(),
                    "portrait" => "720x1600".to_string(),
                    _ => "1920x1080".to_string(),
                };
                if let Some(name) = self.target_container_name() {
                    self.set_container_resolution(&name, &resolution);
                    self.status =
                        format!("container '{name}' resolution mode {value} → {resolution}");
                }
            }
            _ => {}
        }
    }

    fn apply_perf_preset(&mut self, label: &str) {
        let Some(preset) = ENGINE_PRESETS
            .iter()
            .copied()
            .find(|preset| preset.label() == label)
        else {
            return;
        };
        let mut tweaks = self.active_tweaks();
        tweaks.apply_preset(preset);
        self.persist_active_tweaks(&tweaks, format!("perf preset → {}", preset.label()));
    }

    fn mutate_tweaks<F>(&mut self, message: String, mutate: F)
    where
        F: FnOnce(&mut Tweaks),
    {
        let mut tweaks = self.active_tweaks();
        mutate(&mut tweaks);
        self.persist_active_tweaks(&tweaks, message);
    }

    fn persist_active_tweaks(&mut self, tweaks: &Tweaks, message: String) {
        if self.settings_target_game() {
            let tweaks = tweaks.clone();
            self.update_selected_game(message, move |game| game.tweaks = tweaks);
            return;
        }
        let Some(name) = self.target_container_name() else {
            self.status = "no container selected".to_string();
            return;
        };
        let paths = self.paths.clone();
        let info = match load_container(&paths, &name) {
            Ok(info) => info,
            Err(err) => {
                let message = format!("could not load container '{name}': {err}");
                self.status = message.clone();
                self.push_log(message);
                return;
            }
        };
        let mut defaults = ContainerDefaults::from_info(&info);
        defaults.perf_preset = Some(tweaks.perf_preset);
        defaults.tweaks = Some(tweaks.clone());
        let result = set_container_defaults(&paths, &name, &defaults)
            .and_then(|()| set_container_tweaks(&paths, &name, Some(tweaks)));
        match result {
            Ok(()) => {
                self.status = message.clone();
                self.push_log(message);
                self.refresh_components();
                self.sync_launch_options();
                self.rebuild_settings();
            }
            Err(err) => {
                let message = format!("could not save tweaks for '{name}': {err}");
                self.status = message.clone();
                self.push_log(message);
            }
        }
    }

    fn update_selected_game<F>(&mut self, message: String, mutate: F)
    where
        F: FnOnce(&mut GameConfig),
    {
        let Some(mut game) = self.games.get(self.selected).cloned() else {
            self.status = "no game selected".to_string();
            return;
        };
        mutate(&mut game);
        match save_game_profile(&self.paths.games_dir(), &game) {
            Ok(_) => {
                self.status = message.clone();
                self.push_log(format!("{}: {}", game.title, message));
            }
            Err(err) => {
                let message = format!("could not save profile: {err}");
                self.status = message.clone();
                self.push_log(message);
            }
        }
        self.reload_games();
        self.rebuild_settings();
    }

    fn finish_container_write(&mut self, result: tdeck_core::Result<()>, ok: String) {
        match result {
            Ok(()) => {
                self.status = ok.clone();
                self.push_log(ok);
            }
            Err(err) => {
                let message = format!("container update failed: {err}");
                self.status = message.clone();
                self.push_log(message);
            }
        }
        self.refresh_components();
        self.sync_launch_options();
        self.rebuild_settings();
    }

    fn set_container_resolution(&mut self, name: &str, resolution: &str) {
        if validate_resolution(resolution).is_err() {
            self.status = format!("invalid resolution '{resolution}'");
            return;
        }
        let paths = self.paths.clone();
        let info = match load_container(&paths, name) {
            Ok(info) => info,
            Err(err) => {
                let message = format!("could not load container '{name}': {err}");
                self.status = message.clone();
                self.push_log(message);
                return;
            }
        };
        let mut defaults = ContainerDefaults::from_info(&info);
        defaults.resolution = Some(resolution.to_string());
        let result = set_container_defaults(&paths, name, &defaults);
        self.finish_container_write(
            result,
            format!("container '{name}' resolution → {resolution}"),
        );
    }

    fn set_container_x11(&mut self, name: &str, backend: X11Backend) {
        let paths = self.paths.clone();
        let info = match load_container(&paths, name) {
            Ok(info) => info,
            Err(err) => {
                let message = format!("could not load container '{name}': {err}");
                self.status = message.clone();
                self.push_log(message);
                return;
            }
        };
        let mut defaults = ContainerDefaults::from_info(&info);
        defaults.x11_backend = Some(backend);
        let result = set_container_defaults(&paths, name, &defaults);
        self.finish_container_write(
            result,
            format!("container '{name}' x11 → {}", backend.label()),
        );
    }

    fn set_env_value(&mut self, game_target: bool, key: &str, value: &str) {
        let key = key.trim();
        if key.is_empty() || !env_key_valid(key) {
            self.status = format!("invalid environment key '{key}'");
            return;
        }
        if game_target {
            let key = key.to_string();
            let value = value.to_string();
            self.update_selected_game(format!("environment {key} set"), move |game| {
                game.env.insert(key, value);
            });
            return;
        }
        let Some(name) = self.target_container_name() else {
            self.status = "no container selected".to_string();
            return;
        };
        let paths = self.paths.clone();
        let result = load_container(&paths, &name).and_then(|info| {
            let mut env = info.default_env.clone();
            env.insert(key.to_string(), value.to_string());
            set_container_env(&paths, &name, &env)
        });
        self.finish_container_write(
            result,
            format!("environment {key} set on container '{name}'"),
        );
    }

    fn remove_env_value(&mut self, game_target: bool, key: &str) {
        if game_target {
            let key = key.to_string();
            self.update_selected_game(format!("environment {key} removed"), move |game| {
                game.env.remove(&key);
            });
            return;
        }
        let Some(name) = self.target_container_name() else {
            self.status = "no container selected".to_string();
            return;
        };
        let paths = self.paths.clone();
        let result = load_container(&paths, &name).and_then(|info| {
            let mut env = info.default_env.clone();
            env.remove(key);
            set_container_env(&paths, &name, &env)
        });
        self.finish_container_write(
            result,
            format!("environment {key} removed from container '{name}'"),
        );
    }

    fn save_launch_defaults(&mut self) {
        let Some(name) = self.target_container_name() else {
            self.status = "no container selected".to_string();
            return;
        };
        let paths = self.paths.clone();
        let info = match load_container(&paths, &name) {
            Ok(info) => info,
            Err(err) => {
                let message = format!("could not load container '{name}': {err}");
                self.status = message.clone();
                self.push_log(message);
                return;
            }
        };
        let mut defaults = ContainerDefaults::from_info(&info);
        defaults.driver = normalized_optional(self.launch_options.driver.as_deref().unwrap_or(""));
        defaults.dxvk = normalized_optional(self.launch_options.dxvk.as_deref().unwrap_or(""));
        defaults.resolution = normalized_optional(&self.launch_options.resolution);
        defaults.x11_backend = Some(self.launch_options.x11);
        let runner = normalized_optional(self.launch_options.runner.as_deref().unwrap_or(""));
        let result = set_container_runner(&paths, &name, runner.as_deref())
            .and_then(|()| set_container_defaults(&paths, &name, &defaults));
        self.finish_container_write(result, format!("container '{name}' defaults saved"));
    }

    // ── cockpit: settings form submissions ──────────────────────────────────

    fn submit_setting_form(&mut self, form: Form) {
        let value = form.value(0);
        let index = match form.target.clone() {
            Some(FormTarget::Setting(index)) => index,
            _ => return self.fail_form(form, "editor lost its target"),
        };
        let Some(row) = self.settings_rows.get(index).cloned() else {
            return self.fail_form(form, "setting no longer exists");
        };
        self.settings_index = index;
        self.apply_setting_value(row.section, &row.label, value);
    }

    fn submit_env_form(&mut self, form: Form) {
        let key = form.value(0);
        let value = form.value(1);
        if key.is_empty() || !env_key_valid(&key) {
            return self.fail_form(form, format!("invalid environment key '{key}'"));
        }
        match form.target.clone() {
            Some(FormTarget::ContainerEnv(previous)) => {
                if let Some(previous) = previous {
                    if previous != key {
                        self.remove_env_value(false, &previous);
                    }
                }
                self.set_env_value(false, &key, &value);
            }
            Some(FormTarget::GameEnv(previous)) => {
                if let Some(previous) = previous {
                    if previous != key {
                        self.remove_env_value(true, &previous);
                    }
                }
                self.set_env_value(true, &key, &value);
            }
            _ => {
                self.fail_form(form, "environment editor lost its target")
            }
        }
    }

    fn submit_clone_container(&mut self, form: Form) {
        let target = form.value(0);
        if target.is_empty() {
            return self.fail_form(form, "enter a target container name");
        }
        let Some(source) = self.target_container_name() else {
            return self.fail_form(form, "no container selected");
        };
        let paths = self.paths.clone();
        match clone_container(&paths, &source, &target) {
            Ok(info) => {
                self.refresh_components();
                let message = format!("cloned container '{}' to '{}'", source, info.name);
                self.status = message.clone();
                self.push_log(message);
                self.rebuild_settings();
            }
            Err(err) => {
                self.fail_form(form, format!("could not clone container '{source}': {err}"));
            }
        }
    }

    fn submit_drive_map(&mut self, form: Form) {
        let letter = form.value(0);
        let target = form.value(1);
        if letter.chars().count() != 1
            || !letter
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            return self.fail_form(form, "drive letter must be a single A-Z letter");
        }
        if target.is_empty() {
            return self.fail_form(form, "enter a drive target path");
        }
        let Some(name) = self.target_container_name() else {
            return self.fail_form(form, "no container selected");
        };
        let paths = self.paths.clone();
        match add_drive_map(&paths, &name, &letter, Path::new(&target)) {
            Ok(()) => {
                self.refresh_components();
                let message = format!("mapped drive {letter}: in '{name}' → {target}");
                self.status = message.clone();
                self.push_log(message);
                self.rebuild_settings();
            }
            Err(err) => {
                self.fail_form(form, format!("could not map drive: {err}"));
            }
        }
    }

    fn submit_dll_override(&mut self, form: Form) {
        let dll = form.value(0);
        let mode = form.value(1);
        let entry = DllOverride {
            dll: dll.clone(),
            mode: mode.clone(),
        };
        if !entry.is_valid() {
            return self.fail_form(form, format!("invalid DLL override '{dll}={mode}'"));
        }
        let mut tweaks = self.active_tweaks();
        if let Some(existing) = tweaks
            .dll_overrides
            .iter_mut()
            .find(|existing| existing.dll.eq_ignore_ascii_case(&dll))
        {
            existing.mode = mode.clone();
        } else {
            tweaks.dll_overrides.push(entry);
        }
        self.persist_active_tweaks(&tweaks, format!("DLL override {dll}={mode}"));
    }

    // ── cockpit: key router ─────────────────────────────────────────────────

    pub fn handle_key(&mut self, key: KeyEvent) {
        // 1. Pending destructive confirmations consume every key.
        if self.pending_game_delete.is_some() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => self.confirm_delete_game(),
                _ => self.cancel_delete_game(),
            }
            return;
        }
        if self.pending_delete.is_some() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => self.confirm_delete_container(),
                _ => self.cancel_delete_container(),
            }
            return;
        }
        // 2. Overlays own the keyboard while open.
        if self.version_picker_open() {
            self.handle_version_key(key);
            return;
        }
        if self.modal_open() {
            self.handle_modal_key(key);
            return;
        }
        if self.tweaks_editor_open() {
            self.handle_tweaks_key(key);
            return;
        }
        if self.help_open {
            if matches!(
                key.code,
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Char('h')
            ) {
                self.help_open = false;
            }
            return;
        }
        // 3. Search editing swallows printable keys.
        if self.search_focus.is_some() {
            self.handle_search_key(key);
            return;
        }
        // 4. Normal cockpit routing.
        match key.code {
            KeyCode::Esc => {
                if self.focus != Pane::Workspace {
                    self.focus = Pane::Workspace;
                } else {
                    self.status.clear();
                }
            }
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char('?') => self.help_open = true,
            KeyCode::Char('z') => self.toggle_sidebar(),
            KeyCode::Char('1') => self.set_tab(Tab::Launch),
            KeyCode::Char('2') => self.set_tab(Tab::Containers),
            KeyCode::Char('3') => self.set_tab(Tab::Drivers),
            KeyCode::Char('4') => self.set_tab(Tab::Settings),
            KeyCode::Char('5') => self.set_tab(Tab::Hub),
            KeyCode::Char('6') => self.set_tab(Tab::Logs),
            KeyCode::Tab => self.next_pane(),
            KeyCode::BackTab => self.previous_pane(),
            KeyCode::Char('0') => self.next_pane(),
            KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.kill_selected_container()
            }
            KeyCode::Up | KeyCode::Char('k') => self.nav_previous(),
            KeyCode::Down | KeyCode::Char('j') => self.nav_next(),
            KeyCode::Left | KeyCode::Char('h') => {
                if self.tab == Tab::Settings {
                    self.cycle_setting(-1);
                } else if self.tab == Tab::Logs {
                    self.log_filter_previous();
                }
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if self.tab == Tab::Settings {
                    self.cycle_setting(1);
                } else if self.tab == Tab::Logs {
                    self.log_filter_next();
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') if self.tab == Tab::Drivers => {
                self.test_selected_driver_icd()
            }
            KeyCode::Enter | KeyCode::Char(' ') if self.tab == Tab::Hub => {
                self.open_version_picker()
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if self.tab == Tab::Settings {
                    self.activate_setting();
                } else {
                    self.enter_active();
                }
            }
            KeyCode::PageUp => {
                if self.tab == Tab::Logs {
                    self.scroll_log(10);
                }
            }
            KeyCode::PageDown => {
                if self.tab == Tab::Logs {
                    self.scroll_log(-10);
                }
            }
            KeyCode::Delete | KeyCode::Backspace if self.tab == Tab::Settings => {
                self.delete_setting_row()
            }
            KeyCode::Delete | KeyCode::Backspace if self.tab == Tab::Launch => {
                self.request_delete_selected_game()
            }
            KeyCode::Delete | KeyCode::Backspace if self.tab == Tab::Containers => {
                self.request_delete_selected_container()
            }
            KeyCode::Char('t') => self.open_tweaks_editor(),
            KeyCode::Char('T') => self.next_tab(),
            KeyCode::Char('/') => self.focus_search(),
            KeyCode::Char('r')
                if matches!(
                    self.tab,
                    Tab::Launch | Tab::Drivers | Tab::Settings | Tab::Hub | Tab::Logs
                ) =>
            {
                self.refresh_current_tab()
            }
            KeyCode::Char('R') if self.tab == Tab::Launch => {
                if self.ad_hoc_exe.trim().is_empty() {
                    self.open_modal(FormKind::AdHocExe)
                } else {
                    self.run_ad_hoc();
                }
            }
            KeyCode::Char('b') if self.tab == Tab::Launch => {
                self.benchmark_hud = !self.benchmark_hud;
                self.status = format!(
                    "benchmark HUD {}",
                    if self.benchmark_hud { "on" } else { "off" }
                );
            }
            KeyCode::Char('K') => self.kill_all_wine_now(),
            KeyCode::Char('d') => {
                if matches!(self.tab, Tab::Launch | Tab::Containers)
                    && self.focus == Pane::Workspace
                {
                    if self.tab == Tab::Launch {
                        self.cycle_driver(true);
                    } else {
                        self.cycle_container_driver(true);
                    }
                } else {
                    self.run_doctor();
                }
            }
            KeyCode::Char('D') => {
                if matches!(self.tab, Tab::Launch | Tab::Containers)
                    && self.focus == Pane::Workspace
                {
                    if self.tab == Tab::Launch {
                        self.cycle_driver(false);
                    } else {
                        self.cycle_container_driver(false);
                    }
                } else {
                    self.run_doctor();
                }
            }
            KeyCode::Char('c') if self.tab == Tab::Containers => {
                self.launch_selected_container_tool(ContainerTool::Cmd)
            }
            KeyCode::Char('c') if self.tab == Tab::Launch => self.cycle_container(true),
            KeyCode::Char('C') if self.tab == Tab::Launch => self.cycle_container(false),
            KeyCode::Char('f') if self.tab == Tab::Containers => {
                self.launch_selected_container_tool(ContainerTool::FileManager)
            }
            KeyCode::Char('w') if self.tab == Tab::Containers => {
                self.launch_selected_container_tool(ContainerTool::WineCfg)
            }
            KeyCode::Char('g') if self.tab == Tab::Containers => {
                self.launch_selected_container_tool(ContainerTool::Regedit)
            }
            KeyCode::Char('r') if self.tab == Tab::Containers => {
                self.open_modal(FormKind::AdHocExe)
            }
            KeyCode::Char('y') if self.tab == Tab::Containers => self.cycle_container_runner(true),
            KeyCode::Char('Y') if self.tab == Tab::Containers => self.cycle_container_runner(false),
            KeyCode::Char('x') if self.tab == Tab::Containers => self.cycle_container_dxvk(true),
            KeyCode::Char('X') if self.tab == Tab::Containers => self.cycle_container_dxvk(false),
            KeyCode::Char('y') if self.tab == Tab::Launch => self.cycle_game_runner(true),
            KeyCode::Char('Y') if self.tab == Tab::Launch => self.cycle_game_runner(false),
            KeyCode::Char('x') if self.tab == Tab::Launch => self.cycle_game_dxvk(true),
            KeyCode::Char('X') if self.tab == Tab::Launch => self.cycle_game_dxvk(false),
            KeyCode::Char('a') if self.tab == Tab::Launch => self.open_modal(FormKind::AddGame),
            KeyCode::Char('e') if self.tab == Tab::Launch => self.open_modal(FormKind::EditGame),
            // `i` expands/compacts the inspector unless Launch imports a
            // profile, Drivers imports a local driver, or Hub installs the
            // latest release of the highlighted source.
            KeyCode::Char('i')
                if self.focus == Pane::Inspector
                    || matches!(self.tab, Tab::Containers | Tab::Settings | Tab::Logs) =>
            {
                self.toggle_inspector()
            }
            KeyCode::Char('i') if self.tab == Tab::Launch => self.open_modal(FormKind::Import),
            // A dedicated Hub tab owns remote sources; `m` just switches to it.
            KeyCode::Char('m') if self.tab == Tab::Launch => self.set_tab(Tab::Hub),
            KeyCode::Char('n') if matches!(self.tab, Tab::Launch | Tab::Containers) => {
                self.open_modal(FormKind::NewContainer)
            }
            KeyCode::Char('v') if self.tab == Tab::Drivers => self.test_selected_driver_icd(),
            KeyCode::Char('i') if self.tab == Tab::Drivers => self.open_modal(FormKind::Import),
            KeyCode::Char('v') | KeyCode::Char('V') if self.tab == Tab::Hub => {
                self.open_version_picker()
            }
            KeyCode::Char('i') if self.tab == Tab::Hub => self.install_selected_hub_source(),
            KeyCode::Char('c') if self.tab == Tab::Hub => self.cycle_hub_category(),
            KeyCode::Char('H') if self.tab == Tab::Hub => self.open_modal(FormKind::Hub),
            KeyCode::F(5) => self.request_launch(),
            KeyCode::F(1) => self.help_open = true,
            _ => {}
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Tab | KeyCode::BackTab => {
                self.search_focus = None;
            }
            KeyCode::Backspace => {
                if let Some(search) = self.current_search_mut() {
                    search.pop();
                }
            }
            KeyCode::Char(c) if !c.is_control() => {
                if let Some(search) = self.current_search_mut() {
                    search.push(c);
                }
            }
            _ => {}
        }
    }

    fn current_search_mut(&mut self) -> Option<&mut String> {
        match self.search_focus? {
            SearchField::Games => Some(&mut self.game_search),
            SearchField::Containers => Some(&mut self.container_search),
            SearchField::Drivers => Some(&mut self.driver_search),
            SearchField::Hub => Some(&mut self.hub_search),
        }
    }

    fn focus_search(&mut self) {
        match self.tab {
            Tab::Launch => self.search_focus = Some(SearchField::Games),
            Tab::Containers => self.search_focus = Some(SearchField::Containers),
            Tab::Drivers => self.search_focus = Some(SearchField::Drivers),
            Tab::Hub => self.search_focus = Some(SearchField::Hub),
            Tab::Settings | Tab::Logs => {
                self.status =
                    "search is available on Launch, Containers, Drivers and Hub".to_string()
            }
        }
    }

    fn refresh_current_tab(&mut self) {
        match self.tab {
            Tab::Drivers => {
                self.refresh_components();
                self.status = format!("refreshed {}", self.tab.title());
            }
            Tab::Hub => self.refresh_selected_hub_versions(),
            _ => {
                self.refresh_components();
                self.rebuild_settings();
                self.status = format!("refreshed {}", self.tab.title());
            }
        }
    }
}

/// The Termux home directory, also matched literally so logs stay short even
/// when `HOME` points somewhere else.
const TERMUX_HOME: &str = "/data/data/com.termux/files/home";

/// `$HOME`, looked up once for the whole process.
fn home_dir() -> Option<&'static str> {
    static HOME: OnceLock<Option<String>> = OnceLock::new();
    HOME.get_or_init(|| std::env::var("HOME").ok().filter(|home| !home.is_empty()))
        .as_deref()
}

/// Replace every occurrence of the home directory with `~`.
///
/// Idempotent: text that already uses `~` is returned unchanged, and paths
/// that do not live under home (`/sdcard`, `$PREFIX`, …) are untouched.
pub fn shorten_home(text: &str) -> String {
    let mut out = text.replace(TERMUX_HOME, "~");
    if let Some(home) = home_dir() {
        if home != TERMUX_HOME {
            out = out.replace(home, "~");
        }
    }
    out
}

/// `path.display()` shortened for the cockpit.
fn display_path(path: &Path) -> String {
    shorten_home(&path.display().to_string())
}

/// Next/previous index within a filtered list of real indices.
fn step_in_filtered(current: usize, list: &[usize], forward: bool) -> usize {
    if list.is_empty() {
        return current;
    }
    let next = match list.iter().position(|index| *index == current) {
        Some(position) if forward => (position + 1) % list.len(),
        Some(position) => (position + list.len() - 1) % list.len(),
        None => 0,
    };
    list[next]
}

fn step_filter(current: LogFilter, forward: bool) -> LogFilter {
    let list = LogFilter::ALL;
    let index = list
        .iter()
        .position(|filter| *filter == current)
        .unwrap_or(0);
    let next = if forward {
        (index + 1) % list.len()
    } else {
        (index + list.len() - 1) % list.len()
    };
    list[next]
}

fn toggle_value(on: bool) -> String {
    if on {
        "on".to_string()
    } else {
        "off".to_string()
    }
}

fn display_or_default(value: &str, fallback: &str) -> String {
    if value.trim().is_empty() {
        fallback.to_string()
    } else {
        value.to_string()
    }
}

fn env_flag(env: &BTreeMap<String, String>, key: &str) -> bool {
    env.get(key)
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "true" | "yes"
            )
        })
        .unwrap_or(false)
}

fn env_key_valid(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
}

fn apply_flag(list: &mut Vec<String>, flag: &str, on: bool) {
    let exists = list.iter().any(|value| value == flag);
    if on && !exists {
        list.push(flag.to_string());
    } else if !on {
        list.retain(|value| value != flag);
    }
}

fn normalize_runner_name(runner: &str) -> String {
    match runner.trim() {
        "" | "wine" | "system" => "system".to_string(),
        other => other.to_string(),
    }
}

fn normalized_optional(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("system") || value == "none" {
        None
    } else {
        Some(value.to_string())
    }
}

fn resolution_mode(resolution: &str) -> &'static str {
    match resolution.trim() {
        DEFAULT_ALBUM_RESOLUTION => "album",
        "720x1600" => "portrait",
        _ => "landscape",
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

fn choice_field_strings(label: &str, value: &str, choices: Vec<String>, hint: &str) -> TweakField {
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

fn choice_field_static(label: &str, value: &str, choices: &[&str], hint: &str) -> TweakField {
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
        toggle_field("State cache", graphics.dxvk_state_cache, "DXVK_STATE_CACHE"),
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
        text_field("DLL overrides", dlls, "dll=mode;dll=mode, e.g. d3d11=n,b"),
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

fn parse_u8_range(editor: &TweaksEditor, label: &str, max: u8) -> std::result::Result<u8, String> {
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
            return Err(format!("Env variables: '{part}' must look like KEY=VALUE"));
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

/// Sorted directory names directly under `dir`; a missing directory is empty.
fn component_dirs(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .filter(|entry| {
                    entry
                        .file_type()
                        .map(|kind| kind.is_dir())
                        .unwrap_or(false)
                })
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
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
        assert_eq!(app.tab, Tab::Launch);
        app.next_tab();
        assert_eq!(app.tab, Tab::Containers);
        app.next_tab();
        assert_eq!(app.tab, Tab::Drivers);
        app.next_tab();
        assert_eq!(app.tab, Tab::Settings);
        app.next_tab();
        assert_eq!(app.tab, Tab::Hub);
        app.next_tab();
        assert_eq!(app.tab, Tab::Logs);
        app.next_tab();
        assert_eq!(app.tab, Tab::Launch);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Logs);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Hub);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Settings);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Drivers);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Containers);
        app.previous_tab();
        assert_eq!(app.tab, Tab::Launch);
    }

    #[test]
    fn six_tab_order_and_numbers() {
        let (_tmp, app) = app_with_games(&["a"]);
        let order = Tab::ALL;
        for (index, tab) in order.iter().enumerate() {
            assert_eq!(tab.number(), index as u8 + 1);
        }
        assert_eq!(
            order.iter().map(|tab| tab.title()).collect::<Vec<_>>(),
            vec![
                "Launch & Games",
                "Containers",
                "Drivers",
                "Settings & Tweaks",
                "Remote Hub",
                "Logs"
            ]
        );
        assert_eq!(
            order
                .iter()
                .map(|tab| tab.medium_title())
                .collect::<Vec<_>>(),
            vec!["Launch", "Containers", "Drivers", "Tweaks", "Hub", "Logs"]
        );
        assert_eq!(
            order
                .iter()
                .map(|tab| tab.compact_title())
                .collect::<Vec<_>>(),
            vec!["Run", "Box", "Drv", "Cfg", "Hub", "Log"]
        );
        assert!(!app.should_quit);
    }

    #[test]
    fn number_keys_select_all_six_tabs() {
        let (_tmp, mut app) = app_with_games(&[]);
        for (key, tab) in [
            ('1', Tab::Launch),
            ('2', Tab::Containers),
            ('3', Tab::Drivers),
            ('4', Tab::Settings),
            ('5', Tab::Hub),
            ('6', Tab::Logs),
        ] {
            app.handle_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE));
            assert_eq!(app.tab, tab, "key '{key}' should select {tab:?}");
            assert_eq!(app.tab.number(), key.to_digit(10).unwrap() as u8);
        }
    }

    #[test]
    fn nav_selects_hub_sources_on_hub_tab() {
        let (_tmp, mut app) = app_with_games(&[]);
        app.select_tab(Tab::Hub);
        assert_eq!(app.tab, Tab::Hub);
        assert!(app.hub_sources.len() > 2);

        assert_eq!(app.selected_hub, 0);
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.selected_hub, 1);
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(app.selected_hub, 2);
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.selected_hub, 1);
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert_eq!(app.selected_hub, 0);
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.selected_hub, 0, "hub selection clamps at the top");
    }

    #[test]
    fn hub_and_drivers_keys_are_separated() {
        let (_tmp, mut app) = app_with_games(&[]);

        // Drivers: `v` runs the ICD test and never opens the release picker.
        // Point at a profile that is not on disk so the worker fails fast
        // instead of shelling out to the host's `vulkaninfo`.
        app.select_tab(Tab::Drivers);
        app.drivers[0].name = "ghost".to_string();
        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
        assert!(app.status.starts_with("driver test"));
        assert!(!app.version_picker_open());
        wait_for_idle(&mut app);
        assert!(app
            .log
            .iter()
            .any(|line| line.contains("driver test FAILED: ghost")));
        app.drivers = scan_drivers(&app.paths.drivers_dir());

        // Drivers: `i` imports a local driver instead of installing a release.
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        assert!(matches!(
            app.modal.as_ref().map(|form| form.kind),
            Some(FormKind::Import)
        ));
        app.close_modal();

        // Hub: `v` opens the picker and never starts an ICD test.
        app.select_tab(Tab::Hub);
        app.release_hook = Some(std::sync::Arc::new(
            move |_source: &HubSource, limit: usize| {
                assert_eq!(limit, 15);
                Ok(vec![release("v1.0.0", None)])
            },
        ));
        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
        assert!(app.version_picker_open());
        assert!(!app.task_busy());
        assert!(!app.status.contains("driver test"));
        wait_for_idle(&mut app);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.version_picker_open());

        // Hub: Enter opens the picker too.
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.version_picker_open());
        assert!(!app.task_busy());
        assert!(!app.status.contains("driver test"));
        wait_for_idle(&mut app);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        // Hub: `i` installs the latest release of the highlighted source.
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
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        wait_for_idle(&mut app);
        assert_eq!(recorded.lock().unwrap().clone(), Some((source_name, None)));
        assert_eq!(app.tab, Tab::Hub);
    }

    #[test]
    fn selecting_each_tab_sets_the_active_tab() {
        let (_tmp, mut app) = app_with_games(&["a"]);
        app.select_tab(Tab::Containers);
        assert_eq!(app.tab, Tab::Containers);
        assert_eq!(app.tab.number(), 2u8);
        app.select_tab(Tab::Drivers);
        assert_eq!(app.tab, Tab::Drivers);
        assert_eq!(app.tab.number(), 3u8);
        app.select_tab(Tab::Settings);
        assert_eq!(app.tab, Tab::Settings);
        assert_eq!(app.tab.number(), 4u8);
        app.select_tab(Tab::Hub);
        assert_eq!(app.tab, Tab::Hub);
        assert_eq!(app.tab.number(), 5u8);
        app.select_tab(Tab::Logs);
        assert_eq!(app.tab, Tab::Logs);
        assert_eq!(app.tab.number(), 6u8);
        app.select_tab(Tab::Launch);
        assert_eq!(app.tab, Tab::Launch);
        assert_eq!(app.tab.number(), 1u8);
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
    fn hub_category_cycles_and_filters_catalog() {
        let (_tmp, mut app) = app_with_games(&[]);
        let before_label = app.hub_category_label();
        app.cycle_hub_category();
        assert_ne!(app.hub_category_label(), before_label);
        assert_eq!(app.hub_category_label(), CatalogCategory::GpuDrivers.label());

        let catalog_index = app
            .hub_sources
            .iter()
            .position(source_is_catalog)
            .expect("a built-in catalog source");
        app.selected_hub = catalog_index;
        app.hub_category = CatalogCategory::All;
        app.hub_catalog = vec![
            CatalogEntry {
                content_type: "DXVK".to_string(),
                name: "dxvk-2.4".to_string(),
                version_code: "1".to_string(),
                url: "https://example.invalid/dxvk.zip".to_string(),
                channel: Some("stable".to_string()),
            },
            CatalogEntry {
                content_type: "VKD3D".to_string(),
                name: "vkd3d-2.12".to_string(),
                version_code: "2".to_string(),
                url: "https://example.invalid/vkd3d.zip".to_string(),
                channel: None,
            },
        ];

        app.hub_category = CatalogCategory::Dxvk;
        let dxvk = app.filtered_hub_catalog();
        assert_eq!(dxvk.len(), 1);
        assert_eq!(dxvk[0].name, "dxvk-2.4");

        app.hub_category = CatalogCategory::Vkd3d;
        let vkd3d = app.filtered_hub_catalog();
        assert_eq!(vkd3d.len(), 1);
        assert_eq!(vkd3d[0].name, "vkd3d-2.12");

        app.hub_category = CatalogCategory::All;
        app.hub_search = "DXVK".to_string();
        let searched = app.filtered_hub_catalog();
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].name, "dxvk-2.4");

        // Non-catalog sources never expose catalog entries.
        app.selected_hub = 0;
        assert!(!source_is_catalog(&app.hub_sources[0]));
        assert!(app.filtered_hub_catalog().is_empty());
    }

    #[test]
    fn hub_search_focus_edits_query() {
        let (_tmp, mut app) = app_with_games(&[]);
        app.select_tab(Tab::Hub);
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert_eq!(app.search_focus, Some(SearchField::Hub));
        assert_eq!(app.mode(), Mode::Edit);
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(app.hub_search, "dx");
        app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(app.hub_search, "d");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.search_focus, None);
        assert_eq!(app.mode(), Mode::Normal);
    }

    #[test]
    fn container_settings_include_vkd3d_and_translator() {
        let (_tmp, mut app) = app_with_games(&[]);
        let vkd3d_dir = tdeck_core::archive::vkd3d_dir(&app.paths);
        std::fs::create_dir_all(vkd3d_dir.join("vkd3d-b")).unwrap();
        std::fs::create_dir_all(vkd3d_dir.join("vkd3d-a")).unwrap();
        std::fs::write(vkd3d_dir.join("not-a-dir"), b"file").unwrap();
        let translators_dir = tdeck_core::archive::translators_dir(&app.paths);
        std::fs::create_dir_all(translators_dir.join("wowbox64")).unwrap();
        std::fs::create_dir_all(translators_dir.join("custom-translator")).unwrap();

        app.select_tab(Tab::Settings);
        let row = |app: &App, label: &str| {
            app.settings_rows
                .iter()
                .find(|row| row.section == SECTION_CONTAINER && row.label == label)
                .unwrap_or_else(|| panic!("missing container setting {label}"))
                .clone()
        };
        assert_eq!(row(&app, "VKD3D").value, "none");
        assert_eq!(row(&app, "Translator").value, "none");

        assert_eq!(
            app.setting_choices(SECTION_CONTAINER, "VKD3D"),
            vec![
                "none".to_string(),
                "vkd3d-a".to_string(),
                "vkd3d-b".to_string()
            ]
        );
        let translators = app.setting_choices(SECTION_CONTAINER, "Translator");
        assert_eq!(
            translators,
            vec![
                "none".to_string(),
                "wowbox64".to_string(),
                "fexcore".to_string(),
                "custom-translator".to_string()
            ]
        );

        app.apply_setting_value(
            SECTION_CONTAINER,
            "VKD3D",
            "vkd3d-a".to_string(),
        );
        app.apply_setting_value(
            SECTION_CONTAINER,
            "Translator",
            "fexcore".to_string(),
        );
        let info = load_container(&app.paths, "default").unwrap();
        assert_eq!(
            info.default_env.get("TDECK_VKD3D").map(String::as_str),
            Some("vkd3d-a")
        );
        assert_eq!(
            info.default_env.get("TDECK_TRANSLATOR").map(String::as_str),
            Some("fexcore")
        );
        assert_eq!(row(&app, "VKD3D").value, "vkd3d-a");
        assert_eq!(row(&app, "Translator").value, "fexcore");

        app.apply_setting_value(SECTION_CONTAINER, "VKD3D", "none".to_string());
        let info = load_container(&app.paths, "default").unwrap();
        assert!(!info.default_env.contains_key("TDECK_VKD3D"));
        assert_eq!(
            info.default_env.get("TDECK_TRANSLATOR").map(String::as_str),
            Some("fexcore")
        );
        assert_eq!(row(&app, "VKD3D").value, "none");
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
        // A hub install keeps the Hub tab active so progress stays visible.
        assert_eq!(app.tab, Tab::Hub);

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
        set_tweak(
            app.tweaks_editor.as_mut().unwrap(),
            "Env variables",
            "BAD-KEY=1",
        );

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

        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));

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

        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert!(app.pending_delete.is_some());
        // An unrelated key also cancels the pending delete.
        app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        assert!(app.pending_delete.is_none());
        assert!(app.paths.containers_dir().join("extra").is_dir());

        app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert!(app.pending_delete.is_some());
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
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

        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(app.pending_delete.as_deref(), Some("extra"));
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));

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

        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));

        assert_eq!(app.pending_game_delete.as_deref(), Some("demo"));
        assert!(app.status.contains("delete game"));
        assert!(path.is_file());

        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));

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

        app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(app.pending_game_delete.as_deref(), Some("demo"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.pending_game_delete.is_none());
        assert!(path.is_file());
        assert_eq!(app.games.len(), 1);

        app.request_delete_selected_game();
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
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

    #[test]
    fn clean_test_artifacts_action_reports_counts() {
        let (_tmp, mut app) = app_with_games(&[]);
        app.select_tab(Tab::Settings);
        let index = app
            .settings_rows
            .iter()
            .position(|row| row.label == "Clean test artifacts")
            .expect("clean test artifacts row exists");
        app.settings_index = index;

        app.activate_setting();

        assert_eq!(app.status, "cleaned 0 test containers, 0 test games");
    }

    #[test]
    fn settings_rows_cover_every_section_and_clamp_navigation() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        app.select_tab(Tab::Settings);

        assert!(!app.settings_rows.is_empty());
        for section in [
            SECTION_CONTAINER,
            SECTION_ENGINE,
            SECTION_BOX64,
            SECTION_X11,
            SECTION_ENV,
            SECTION_SYSTEM,
        ] {
            assert!(
                app.settings_rows.iter().any(|row| row.section == section),
                "missing settings section {section}"
            );
        }

        app.settings_index = 0;
        app.setting_previous();
        assert_eq!(app.settings_index, 0);
        for _ in 0..(app.settings_rows.len() + 5) {
            app.setting_next();
        }
        assert_eq!(app.settings_index, app.settings_rows.len() - 1);
        assert!(app.settings_scroll <= app.settings_index);
    }

    #[test]
    fn search_filters_lists_case_insensitively() {
        let (_tmp, mut app) = app_with_games(&["alpha", "beta"]);
        app.game_search = "ALP".to_string();
        assert_eq!(app.filtered_games(), vec![0]);
        app.game_search = "zzz".to_string();
        assert!(app.filtered_games().is_empty());
        app.game_search.clear();
        assert_eq!(app.filtered_games().len(), 2);

        app.container_search = "WIN".to_string();
        let _ = app.filtered_containers();

        app.driver_search = "SYS".to_string();
        assert_eq!(app.filtered_drivers().len(), 1);
    }

    #[test]
    fn handle_key_focuses_and_leaves_search_mode() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert_eq!(app.mode(), Mode::Edit);
        assert_eq!(app.search_focus, Some(SearchField::Games));

        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(app.game_search, "x");
        app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert!(app.game_search.is_empty());

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.search_focus, None);
        assert_eq!(app.mode(), Mode::Normal);
    }

    #[test]
    fn handle_key_switches_tabs_toggles_help_and_sidebar() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        app.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE));
        assert_eq!(app.tab, Tab::Settings);

        app.handle_key(KeyEvent::new(KeyCode::Char('5'), KeyModifiers::NONE));
        assert_eq!(app.tab, Tab::Hub);
        app.handle_key(KeyEvent::new(KeyCode::Char('6'), KeyModifiers::NONE));
        assert_eq!(app.tab, Tab::Logs);

        app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        assert!(app.help_open);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.help_open);

        app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        assert!(!app.sidebar_open);
        assert_ne!(app.focus, Pane::Sidebar);
    }

    #[test]
    fn toggling_a_setting_persists_to_the_game_profile() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        let index = app
            .settings_rows
            .iter()
            .position(|row| row.label == "DXVK_ASYNC")
            .expect("engine row exists");
        app.settings_index = index;
        let before = app.games[0].tweaks.graphics.dxvk_async;

        app.activate_setting();
        assert_ne!(app.games[0].tweaks.graphics.dxvk_async, before);
        let (games, _) = load_games_report(&app.paths.games_dir());
        assert_eq!(games[0].tweaks.graphics.dxvk_async, !before);
    }

    #[test]
    fn environment_rows_add_and_remove_container_defaults() {
        let (_tmp, mut app) = app_with_games(&[]);
        app.select_tab(Tab::Settings);
        let index = app
            .settings_rows
            .iter()
            .position(|row| row.label == "Add environment override")
            .expect("add env row exists");
        app.settings_index = index;
        app.activate_setting();
        set_field(&mut app, "Key", "MY_VAR");
        set_field(&mut app, "Value", "42");
        app.submit_modal();

        let info = load_container(&app.paths, "default").unwrap();
        assert_eq!(
            info.default_env.get("MY_VAR").map(String::as_str),
            Some("42")
        );

        let index = app
            .settings_rows
            .iter()
            .position(|row| row.label == "Container ENV MY_VAR")
            .expect("env row is listed");
        app.settings_index = index;
        app.delete_setting_row();
        let info = load_container(&app.paths, "default").unwrap();
        assert!(!info.default_env.contains_key("MY_VAR"));
    }

    #[test]
    fn update_width_hides_sidebar_in_portrait() {
        let (_tmp, mut app) = app_with_games(&["demo"]);

        app.update_width(78);
        assert!(!app.sidebar_open, "portrait hides the sidebar by default");
        app.update_width(105);
        assert!(app.sidebar_open, "landscape shows the sidebar by default");
        app.update_width(130);
        assert!(app.sidebar_open);

        app.toggle_sidebar();
        assert!(!app.sidebar_open);
        app.update_width(130);
        assert!(
            !app.sidebar_open,
            "a manual toggle must win over the width default"
        );
    }

    #[test]
    fn toggle_inspector_changes_state() {
        let (_tmp, mut app) = app_with_games(&["demo"]);
        assert!(app.inspector_expanded);

        app.toggle_inspector();
        assert!(!app.inspector_expanded);
        assert_eq!(app.status, "inspector compact");

        app.toggle_inspector();
        assert!(app.inspector_expanded);
        assert_eq!(app.status, "inspector expanded");
    }

    #[test]
    fn i_toggles_inspector_when_inspector_focused() {
        let (_tmp, mut app) = app_with_games(&["demo"]);

        // Focus on the inspector wins even on Launch, where `i` imports.
        app.focus = Pane::Inspector;
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        assert!(!app.inspector_expanded);
        assert!(app.modal.is_none());

        // Logs has no import action, so `i` toggles without inspector focus.
        app.set_tab(Tab::Logs);
        app.focus = Pane::Workspace;
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        assert!(app.inspector_expanded);

        // Launch keeps `i` as Import when the workspace owns focus.
        app.set_tab(Tab::Launch);
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        assert!(app.modal.is_some());
    }

    #[test]
    fn shorten_home_replaces_home_anywhere() {
        let text = "/data/data/com.termux/files/home/games/a:\
                    /data/data/com.termux/files/home/games/b";
        let shortened = shorten_home(text);
        assert_eq!(shortened, "~/games/a:~/games/b");
        assert_eq!(shorten_home(&shortened), shortened, "shortening is idempotent");
        assert_eq!(shorten_home("/sdcard/games"), "/sdcard/games");
        assert_eq!(shorten_home("relative/path"), "relative/path");
    }

    #[test]
    fn tab_compact_and_medium_titles_are_stable() {
        assert_eq!(Tab::Launch.medium_title(), "Launch");
        assert_eq!(Tab::Containers.medium_title(), "Containers");
        assert_eq!(Tab::Drivers.medium_title(), "Drivers");
        assert_eq!(Tab::Settings.medium_title(), "Tweaks");
        assert_eq!(Tab::Hub.medium_title(), "Hub");
        assert_eq!(Tab::Logs.medium_title(), "Logs");

        assert_eq!(Tab::Launch.compact_title(), "Run");
        assert_eq!(Tab::Containers.compact_title(), "Box");
        assert_eq!(Tab::Drivers.compact_title(), "Drv");
        assert_eq!(Tab::Settings.compact_title(), "Cfg");
        assert_eq!(Tab::Hub.compact_title(), "Hub");
        assert_eq!(Tab::Logs.compact_title(), "Log");
    }
}
