//! Core of TermuxDeck.
//!
//! Owns everything that is not UI: the on-disk layout, game / driver /
//! container models, session detection, driver isolation and process spawning.

#![forbid(unsafe_code)]

pub mod adpkg;
pub mod archive;
pub mod bootstrap;
pub mod config;
pub mod container_runner;
pub mod containers;
pub mod discover;
pub mod drivers;
pub mod dxvk;
pub mod env;
pub mod error;
pub mod hub;
pub mod inject;
pub mod launch;
pub mod models;
pub mod paths;
pub mod runners;
pub mod session;
pub mod system_deps;
pub mod task;
pub mod telemetry;
pub mod tweaks;
pub mod util;
pub mod x11;

pub use bootstrap::{auto_bootstrap, BootstrapReport};
pub use container_runner::{
    container_status, kill_all_wine, kill_container, launch_container_desktop,
    launch_container_desktop_with, launch_container_tool, launch_container_tool_with,
    plan_ad_hoc_exe, plan_container_launch, plan_container_launch_with, run_ad_hoc_exe,
    run_ad_hoc_exe_with, ContainerLaunchOptions, ContainerStatus, ContainerTool, WineKillSummary,
};
pub use containers::{
    clean_test_artifacts, delete_container, preview_test_artifacts, set_container_defaults,
    set_container_env, set_container_runner, set_container_tweaks, CleanReport, ContainerDefaults,
};
pub use env::{native_wayland_requested, runner_has_winewayland};
pub use discover::{
    auto_discover, auto_discover_in, import_path, ComponentKind, DiscoverReport, Discovered,
};
pub use drivers::{test_driver_icd, DriverTestReport, VULKANINFO_TIMEOUT};
pub use error::{Error, Result};
pub use hub::{
    available_sources, builtin_sources, download_url_with_progress, fetch_repo_releases,
    fetch_repo_releases_cached, fetch_source_releases, fetch_source_releases_cached,
    install_from_hub, install_from_hub_with_progress, load_hub, save_hub,
    DownloadProgress, HubConfig, HubKind, HubSource, InstalledComponent, ReleaseAsset,
    ReleaseVersion, HUB_RELEASE_CACHE_TTL,
};
pub use launch::{launch_game, launch_game_with_x11_backend, LaunchPlan};
pub use models::{
    ContainerInfo, DriverKind, DriverProfile, DxvkProfile, GameConfig, RunnerKind, WineArch,
};
pub use paths::DeckPaths;
pub use runners::{
    detect_binary_arch, scan_all_runner_info, scan_all_runners, scan_runner_info,
    system_wine_candidates, system_wine_candidates_in, BinaryArch, RunnerInfo, SystemWine,
};
pub use session::{SessionInfo, SessionMode};
pub use task::{TaskLock, TaskLockGuard};
pub use telemetry::{collect as collect_telemetry, TelemetrySnapshot};
pub use tweaks::{
    Box64Tweaks, DllOverride, GraphicsTweaks, PerfPreset, ServicesMode, Tweaks, WineTweaks,
};
pub use util::{detect_screen_resolution, parse_wm_size, DEFAULT_ALBUM_RESOLUTION};
pub use x11::{installed_backends, resolve_binary, X11Backend};

/// Library version taken from Cargo metadata.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
